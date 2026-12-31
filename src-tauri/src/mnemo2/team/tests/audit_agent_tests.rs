//! Audits run as Claude Code agents and path-filtered checks.
use super::*;
// ---------------------------------------------------------------------------
// Audits on Claude Code agent tiers (plan c0387e12): an audit on a tier that
// runs as a Claude Code agent while Claude Code leads is a read-only agent.
// ---------------------------------------------------------------------------

/// An idle implementation worker on the fixture's board plan, with a live
/// checkout, ready to be audited.
async fn audit_target_in(fixture: &RoutingFixture, id: &str) -> WorkerRecord {
    let mut target = worker(fixture._root.path(), id);
    target.plan_id = Some(fixture.plan_id.clone());
    target.plan_step = Some(0);
    target.report = Some("IMPLEMENTER SUMMARY: everything is perfect".to_string());
    provision_agent_worktree(
        fixture.git.as_git(),
        fixture._root.path().to_path_buf(),
        target.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the audit target");
    fixture.team.records.lock().await.push(target.clone());
    target
}

#[tokio::test]
async fn a_high_tier_audit_runs_as_a_claude_agent_when_claude_code_leads() {
    crate::mnemo2::test_budget::within_budget("a_high_tier_audit_runs_as_a_claude_agent_when_claude_code_leads", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let target = audit_target_in(&fixture, "tgtone0001").await;

        let answer = fixture
            .team
            .handle_lead_host_tool_from(
                "team_audit_dispatch",
                json!({
                    "worker_id": target.id,
                    "reviewer_id": "agentaudit01",
                    "brief": "Audit the step independently.",
                }),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let answer_json: Value =
            serde_json::from_str(answer.output.lines().next().expect("the answer's JSON line"))
                .expect("the audit answer JSON");
        let block = &answer_json["result"]["claude_agent"];
        assert_eq!(block["model"], json!("opus"), "{answer_json}");
        assert_eq!(block["subagent_type"], json!(super::record::AUDIT_SUBAGENT_TYPE), "{answer_json}");
        // The block carries a short pointer; the audit prompt is in the file.
        let prompt = block["prompt"].as_str().expect("the audit prompt");
        assert!(prompt.starts_with("Mnemo launch token: mnemo-launch-"), "{prompt}");
        assert!(prompt.chars().count() <= 1_200, "{prompt}");
        assert!(answer.output.len() < 4_000, "the reply is {} bytes", answer.output.len());
        let file = super::dispatch::agent_prompt_file(&fixture.team.workspace_root, "agentaudit01");
        assert!(prompt.contains(&file.display().to_string()), "{prompt}");
        let full = std::fs::read_to_string(&file).expect("the prompt file");
        assert!(full.contains("# Independent read-only audit"), "{full}");
        assert!(full.contains("Audit the step independently."), "{full}");
        assert!(!full.contains("IMPLEMENTER SUMMARY"), "never the worker's summary: {full}");
        assert!(!full.contains("commit your work"), "an audit commits nothing: {full}");
        assert!(!prompt.contains("IMPLEMENTER SUMMARY"), "never the worker's summary: {prompt}");
        assert!(!prompt.contains("commit your work"), "an audit commits nothing: {prompt}");
        // The agent gate tells the audit's launch apart, without spending it.
        let owner = Some(("agentaudit01".to_string(), true));
        assert_eq!(fixture.team.launch_token_owner(prompt).await, owner);
        assert_eq!(fixture.team.launch_token_owner(prompt).await, owner);
        assert_eq!(fixture.team.launch_token_owner("no token").await, None);
        let checkout = fixture.team.worker("agentaudit01").await.expect("audit").worktree;
        assert!(prompt.contains(&checkout.display().to_string()), "the prompt names the checkout: {prompt}");
        assert!(fixture.team.is_audit_worker("agentaudit01").await);
        assert!(!fixture.team.is_audit_worker(&target.id).await);

        let audit = fixture.team.worker("agentaudit01").await.expect("the audit record");
        assert_eq!(audit.kind, "audit");
        assert_eq!(audit.claude_agent.as_deref(), Some("opus"));
        assert_eq!(audit.tier.as_deref(), Some("high"));
        assert_eq!(audit.status, WorkerStatus::Working);
        assert!(audit.launch_token.is_some());
        assert!(
            fixture.team.live.lock().await.get("agentaudit01").is_none(),
            "a Claude audit has no Mnemo session"
        );
        let target = fixture.team.worker(&target.id).await.expect("the target");
        assert_eq!(target.audits, 1, "the audit still counts on its target");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_mnemo_led_audit_keeps_the_tier_model() {
    crate::mnemo2::test_budget::within_budget("a_mnemo_led_audit_keeps_the_tier_model", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        let target = audit_target_in(&fixture, "tgttwo0002").await;

        // Mnemo2's own lead leads: the high tier runs on its Mnemo model.
        let answer = fixture
            .team
            .handle_lead_host_tool(
                "team_audit_dispatch",
                json!({ "worker_id": target.id, "reviewer_id": "mnemoledau01" }),
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let data = answer.data.as_ref().expect("the answer data");
        assert!(data["claude_agent"].is_null(), "{data}");
        let audit = fixture.team.worker("mnemoledau01").await.expect("the audit record");
        assert!(audit.claude_agent.is_none());
        assert_eq!(audit.model.as_deref(), Some("test/scripted-difficult"));
        assert_eq!(audit.tier.as_deref(), Some("high"));

        // Claude Code leads, but an explicit Mnemo model keeps the audit on it.
        let target = audit_target_in(&fixture, "tgtthree003").await;
        assert!(fixture.team.attach_external_lead());
        let answer = fixture
            .team
            .handle_lead_host_tool_from(
                "team_audit_dispatch",
                json!({
                    "worker_id": target.id,
                    "reviewer_id": "explicitau02",
                    "model": "test/scripted-difficult",
                }),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let data = answer.data.as_ref().expect("the answer data");
        assert!(data["claude_agent"].is_null(), "{data}");
        let audit = fixture.team.worker("explicitau02").await.expect("the audit record");
        assert!(audit.claude_agent.is_none());
        assert_eq!(audit.model.as_deref(), Some("test/scripted-difficult"));
        fixture.team.shutdown().await;
    })
    .await;
}

/// A 100,000-byte target diff with its stat and changed-file list (FakeGit
/// stubs; the `diff` stub comes last so the more specific ones win), and
/// 25 KB of filler appended to the fixture's plan document.
fn stub_large_audit_change(fixture: &RoutingFixture) {
    let fake = fixture.git.as_fake();
    fake.stub_run(&["diff", "--stat"], " src/big.rs | 2000 ++++\n 1 file changed\n");
    fake.stub_run(
        &["diff", "--name-status"],
        "M\tsrc/big.rs\nA\tsrc/new_module.rs\n",
    );
    let mut diff = String::from("diff --git a/src/big.rs b/src/big.rs\n");
    while diff.len() < 100_000 {
        diff.push_str("+ one added line of the large change\n");
    }
    diff.truncate(100_000);
    fake.stub_run(&["diff"], &diff);
    let plan = fixture
        ._root
        .path()
        .join(".coding/plans")
        .join(format!("{}.md", fixture.plan_id));
    let mut doc = std::fs::read_to_string(&plan).expect("the plan document");
    doc.push('\n');
    while doc.len() < 26_000 {
        doc.push_str("PLAN-CONTEXT-FILLER a verified fact about the code under change.\n");
    }
    std::fs::write(&plan, doc).expect("grow the plan document");
}

#[tokio::test]
async fn a_claude_agent_audit_prompt_fits_the_lead_tool_output() {
    crate::mnemo2::test_budget::within_budget("a_claude_agent_audit_prompt_fits_the_lead_tool_output", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let target = audit_target_in(&fixture, "tgtbig0001").await;
        stub_large_audit_change(&fixture);

        let answer = fixture
            .team
            .handle_lead_host_tool_from(
                "team_audit_dispatch",
                json!({
                    "worker_id": target.id,
                    "reviewer_id": "bigaudit0001",
                    "brief": "Audit the step independently.",
                }),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let answer_json: Value =
            serde_json::from_str(answer.output.lines().next().expect("the answer's JSON line"))
                .expect("the audit answer JSON");
        // The reply stays small; the full audit prompt is in the prompt file.
        assert!(answer.output.len() < 4_000, "the reply is {} bytes", answer.output.len());
        let pointer = answer_json["result"]["claude_agent"]["prompt"]
            .as_str()
            .expect("the audit prompt");
        assert!(pointer.chars().count() <= 1_200, "{pointer}");
        let file = super::dispatch::agent_prompt_file(&fixture.team.workspace_root, "bigaudit0001");
        let prompt = &std::fs::read_to_string(&file).expect("the prompt file");
        let chars = prompt.chars().count();
        assert!(chars <= 30_000, "the prompt is {chars} chars");
        assert!(prompt.contains("### Changed files (read them in your checkout)"), "{prompt}");
        assert!(prompt.contains("A\tsrc/new_module.rs"), "{prompt}");
        assert!(
            prompt.contains("[truncated — 12000 of 100000 bytes shown; read the remainder in your checkout at the audited tip]"),
            "the diff cut is visible: {prompt}"
        );
        assert!(
            prompt.contains(&format!("read .coding/plans/{}.md in your checkout]", fixture.plan_id)),
            "the plan cut is visible: {prompt}"
        );
        // The header, the lead's instructions and the closing rules stay whole.
        assert!(prompt.contains("# Independent read-only audit"), "{prompt}");
        assert!(prompt.contains("Audit the step independently."), "{prompt}");
        assert!(prompt.contains("## Your task"), "{prompt}");
        assert!(prompt.contains("End your turn with your findings"), "{prompt}");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_mnemo_model_audit_brief_keeps_the_48k_diff() {
    crate::mnemo2::test_budget::within_budget("a_mnemo_model_audit_brief_keeps_the_48k_diff", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        let target = audit_target_in(&fixture, "tgtbig0002").await;
        stub_large_audit_change(&fixture);

        let answer = fixture
            .team
            .handle_lead_host_tool(
                "team_audit_dispatch",
                json!({ "worker_id": target.id, "reviewer_id": "bigaudit0002" }),
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let audit = fixture.team.worker("bigaudit0002").await.expect("the audit record");
        assert!(audit.claude_agent.is_none());
        assert!(
            audit.brief.contains("[truncated — 48000 of 100000 bytes shown; read the remainder in your checkout at the audited tip]"),
            "a model audit keeps the 48,000-byte diff"
        );
        assert!(!audit.brief.contains("### Changed files"), "no changed-files list");
        assert!(!audit.brief.contains(".coding/plans/"), "the plan context is never cut");
        let filler = "PLAN-CONTEXT-FILLER a verified fact about the code under change.\n";
        assert!(audit.brief.matches(filler).count() > 300, "the whole plan context");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_dirty_claude_audit_checkout_fails_the_audit() {
    let fixture = agent_fixture_real(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let target = audit_target_in(&fixture, "tgtfour0004").await;
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_audit_dispatch",
            json!({ "worker_id": target.id, "reviewer_id": "dirtyaudit01" }),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let audit = fixture.team.worker("dirtyaudit01").await.expect("the audit record");
    assert!(audit.claude_agent.is_some(), "{audit:?}");

    // The agent wrote into its read-only checkout.
    std::fs::write(audit.worktree.join("sneaky.txt"), "written by the audit").expect("write");
    let finished = fixture
        .team
        .agent_done("dirtyaudit01", "No findings.".into(), false)
        .await
        .expect("the run closes");
    assert_eq!(finished.status, WorkerStatus::Failed, "{finished:?}");
    let report = finished.report.clone().unwrap_or_default();
    assert!(report.starts_with("Audit failed:"), "{report}");
    assert!(report.contains("sneaky.txt"), "{report}");
    assert!(audit_finished(&finished), "a failed agent audit has ended for good");

    // A failed audit can never be linked as the independent review.
    let records = fixture.team.records.lock().await.clone();
    let evidence = ReviewEvidence {
        independent_reviewer_id: Some("dirtyaudit01".into()),
        audit_adjudication: Some("Read the audit.".into()),
        ..evidence()
    };
    let tip = finished.audit_tip.clone().expect("the audited tip");
    let refused = super::audit::validate_audit_linkage(&records, &evidence, &target.id, &tip)
        .expect_err("a failed audit is not linked");
    assert!(refused.contains("can never be linked"), "{refused}");

    // Its pool checkout goes back, the audit's writes discarded; the reason
    // stays on the record.
    let pool = finished.worktree.clone();
    assert!(mnemo::app::worktrees::is_pool_checkout(&pool), "{}", pool.display());
    fixture.team.release_idle_checkouts().await;
    let released = fixture.team.worker("dirtyaudit01").await.expect("the audit record");
    assert!(released.worktree.as_os_str().is_empty(), "{released:?}");
    assert!(!pool.join("sneaky.txt").exists(), "the audit's writes are discarded");
    assert!(released.audit_violation.is_some(), "the reason stays: {released:?}");
    assert_eq!(released.report, finished.report);

    // A clean checkout at the audited tip finishes as usual.
    let target = audit_target_in(&fixture, "tgtfive0005").await;
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_audit_dispatch",
            json!({ "worker_id": target.id, "reviewer_id": "cleanaudit01" }),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let clean = fixture
        .team
        .agent_done("cleanaudit01", "No findings.".into(), false)
        .await
        .expect("the clean run closes");
    assert_eq!(clean.status, WorkerStatus::Completed, "{clean:?}");
    assert_eq!(clean.report.as_deref(), Some("No findings."));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn an_unreported_audit_resumed_onto_an_agent_tier_gets_the_audit_agent_block() {
    crate::mnemo2::test_budget::within_budget("an_unreported_audit_resumed_onto_an_agent_tier_gets_the_audit_agent_block", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        let target = audit_target_in(&fixture, "tgtsix0006").await;
        // Dispatched while Mnemo2's own lead led: a Mnemo audit.
        let (audit, _) = fixture
            .team
            .audit_dispatch(&target.id, "resumeaudit1", None, None, None)
            .await
            .expect("the Mnemo audit");
        assert!(audit.claude_agent.is_none());
        fixture.team.stop(&audit.id).await.expect("stop the audit");

        assert!(fixture.team.attach_external_lead());
        let answer = fixture
            .team
            .handle_lead_host_tool_from(
                "team_resume",
                json!({ "worker_id": audit.id, "tier": "high" }),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let data = answer.data.as_ref().expect("the answer data");
        let block = &data["claude_agent"];
        assert_eq!(block["subagent_type"], json!(super::record::AUDIT_SUBAGENT_TYPE), "{data}");
        assert_eq!(block["model"], json!("opus"), "{data}");
        let pointer = block["prompt"].as_str().expect("the audit prompt");
        assert!(pointer.starts_with("Mnemo launch token: mnemo-launch-"), "{pointer}");
        let file = super::dispatch::agent_prompt_file(&fixture.team.workspace_root, &audit.id);
        let prompt = std::fs::read_to_string(&file).expect("the prompt file");
        assert!(prompt.contains("# Independent read-only audit"), "{prompt}");
        assert!(!prompt.contains("already worked on this step"), "{prompt}");
        let resumed = fixture.team.worker(&audit.id).await.expect("the audit");
        assert_eq!(resumed.claude_agent.as_deref(), Some("opus"));
        assert_eq!(resumed.status, WorkerStatus::Working);
        assert!(fixture.rows().is_empty(), "audit switches are not training labels");
        fixture.team.shutdown().await;
    })
    .await;
}

/// A Claude Code audit dispatched from the external lead on the fixture's
/// agent tier, for a fresh target `target_id`.
async fn claude_audit_in(fixture: &RoutingFixture, target_id: &str, audit_id: &str) -> WorkerRecord {
    let target = audit_target_in(fixture, target_id).await;
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_audit_dispatch",
            json!({ "worker_id": target.id, "reviewer_id": audit_id }),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let audit = fixture.team.worker(audit_id).await.expect("the audit record");
    assert!(audit.claude_agent.is_some(), "{audit:?}");
    audit
}

#[tokio::test]
async fn a_failed_audit_is_not_reused_by_its_reviewer_id() {
    crate::mnemo2::test_budget::within_budget("a_failed_audit_is_not_reused_by_its_reviewer_id", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let audit = claude_audit_in(&fixture, "reusetgt010", "reuseaudit10").await;
        std::fs::write(audit.worktree.join("sneaky.txt"), "written by the audit").expect("write");
        let failed = fixture
            .team
            .agent_done(&audit.id, "No findings.".into(), false)
            .await
            .expect("the run closes");
        assert_eq!(failed.status, WorkerStatus::Failed, "{failed:?}");
        let refusal =
            "Audit reuseaudit10 ended without a usable report; dispatch a fresh audit with a new reviewer_id.";

        // The same reviewer_id for the same target and tip: refused, not
        // restarted or handed back.
        let target = failed.audit_target.clone().expect("the target");
        let answer = fixture
            .team
            .handle_lead_host_tool_from(
                "team_audit_dispatch",
                json!({ "worker_id": target, "reviewer_id": audit.id }),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(!answer.success, "{}", answer.output);
        assert!(answer.output.contains(refusal), "{}", answer.output);
        let after = fixture.team.worker(&audit.id).await.expect("the audit");
        assert_eq!(after.status, WorkerStatus::Failed, "{after:?}");

        // Resume, compact, message and model change say the same.
        let error = fixture.team.resume(&audit.id).await.expect_err("resume refuses it");
        assert_eq!(error, refusal);
        let error = fixture.team.compact(&audit.id).await.expect_err("compact refuses it");
        assert_eq!(error, refusal);
        let error = fixture
            .team
            .message(&audit.id, "Look again.".into(), MessageSender::ExternalLead)
            .await
            .expect_err("team_message refuses it");
        assert_eq!(error, refusal);
        let error = fixture
            .team
            .change_model(&audit.id, Some("test/scripted-average".into()), None, ChangeSource::User)
            .await
            .expect_err("a model change refuses it");
        assert_eq!(error, refusal);
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_failed_claude_audit_with_a_clean_checkout_is_not_reused() {
    crate::mnemo2::test_budget::within_budget("a_failed_claude_audit_with_a_clean_checkout_is_not_reused", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let audit = claude_audit_in(&fixture, "gaveuptgt12", "gaveupaud12").await;
        let failed = fixture
            .team
            .agent_done(&audit.id, "The agent gave up.".into(), true)
            .await
            .expect("the failed run closes");
        assert_eq!(failed.status, WorkerStatus::Failed, "{failed:?}");
        assert!(failed.audit_violation.is_none(), "a clean checkout: {failed:?}");
        assert!(!failed.report_delivered, "{failed:?}");

        let target = failed.audit_target.clone().expect("the target");
        let answer = fixture
            .team
            .handle_lead_host_tool_from(
                "team_audit_dispatch",
                json!({ "worker_id": target, "reviewer_id": audit.id }),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(!answer.success, "{}", answer.output);
        assert!(
            answer.output.contains(
                "Audit gaveupaud12 ended without a usable report; dispatch a fresh audit with a new reviewer_id."
            ),
            "{}",
            answer.output
        );
        let after = fixture.team.worker(&audit.id).await.expect("the audit");
        assert_eq!(after.status, WorkerStatus::Failed, "{after:?}");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_delivered_audit_retry_returns_the_existing_record() {
    crate::mnemo2::test_budget::within_budget("a_delivered_audit_retry_returns_the_existing_record", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let audit = claude_audit_in(&fixture, "retrytgt011", "retryaudit11").await;
        let delivered = fixture
            .team
            .agent_done(&audit.id, "No findings.".into(), false)
            .await
            .expect("the clean run closes");
        assert_eq!(delivered.status, WorkerStatus::Completed, "{delivered:?}");

        // A timed-out dispatch retried with the same reviewer_id for the same
        // target and tip: an idempotent reuse of the delivered audit.
        let target = delivered.audit_target.clone().expect("the target");
        let answer = fixture
            .team
            .handle_lead_host_tool_from(
                "team_audit_dispatch",
                json!({ "worker_id": target, "reviewer_id": audit.id }),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let receipt: Value =
            serde_json::from_str(answer.output.lines().next().expect("the answer's JSON line"))
                .expect("the receipt JSON");
        assert_eq!(receipt.pointer("/result/reused"), Some(&json!(true)), "{receipt}");
        let after = fixture.team.worker(&audit.id).await.expect("the audit");
        assert_eq!(after.status, WorkerStatus::Completed);
        assert_eq!(after.report.as_deref(), Some("No findings."));
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_failed_claude_audit_stays_unlinkable_after_team_stop() {
    crate::mnemo2::test_budget::within_budget("a_failed_claude_audit_stays_unlinkable_after_team_stop", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let audit = claude_audit_in(&fixture, "stopone0007", "stopaudit07").await;
        std::fs::write(audit.worktree.join("sneaky.txt"), "written by the audit").expect("write");
        let failed = fixture
            .team
            .agent_done(&audit.id, "No findings.".into(), false)
            .await
            .expect("the run closes");
        assert_eq!(failed.status, WorkerStatus::Failed);
        // The failed notice's own advice used to be: team_stop it.
        fixture.team.stop(&audit.id).await.expect("stop the failed audit");
        let stopped = fixture.team.worker(&audit.id).await.expect("the audit");
        assert_eq!(stopped.status, WorkerStatus::Stopped);

        let records = fixture.team.records.lock().await.clone();
        let linked = ReviewEvidence {
            independent_reviewer_id: Some(audit.id.clone()),
            audit_adjudication: Some("Read the audit.".into()),
            ..evidence()
        };
        let tip = stopped.audit_tip.clone().expect("the audited tip");
        let target = stopped.audit_target.clone().expect("the target");
        super::audit::validate_audit_linkage(&records, &linked, &target, &tip)
            .expect_err("a failed audit is never linked, stopped or not");

        // A clean, completed audit that is stopped afterwards is still linkable.
        let clean = claude_audit_in(&fixture, "stoptwo0008", "cleanstop08").await;
        fixture
            .team
            .agent_done(&clean.id, "No findings.".into(), false)
            .await
            .expect("the clean run closes");
        fixture.team.stop(&clean.id).await.expect("stop the used audit");
        let records = fixture.team.records.lock().await.clone();
        let linked = ReviewEvidence {
            independent_reviewer_id: Some(clean.id.clone()),
            ..linked
        };
        super::audit::validate_audit_linkage(
            &records,
            &linked,
            clean.audit_target.as_deref().expect("target"),
            clean.audit_tip.as_deref().expect("tip"),
        )
        .expect("a clean audit stays linkable after its stop");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_dirty_claude_audit_fails_when_mnemo_finishes_it() {
    crate::mnemo2::test_budget::within_budget("a_dirty_claude_audit_fails_when_mnemo_finishes_it", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let audit = claude_audit_in(&fixture, "autotgt0009", "autoaudit09").await;
        fixture
            .team
            .update_worker(&audit.id, |worker| worker.claude_agent_id = Some("a9b8c7".into()))
            .await;
        std::fs::write(audit.worktree.join("sneaky.txt"), "written by the audit").expect("write");
        fixture.team.drain_external_notices();
        let run = super::agent_watch::FinishedRun {
            worker_id: audit.id.clone(),
            agent_id: "a9b8c7".into(),
            turns: 0,
            transcript: None,
            report: Some("No findings.".into()),
        };
        assert!(fixture.team.auto_finish_agent(&run).await.expect("no error"));
        let failed = fixture.team.worker(&audit.id).await.expect("the audit");
        assert_eq!(failed.status, WorkerStatus::Failed, "{failed:?}");
        let report = failed.report.clone().unwrap_or_default();
        assert!(report.starts_with("Audit failed:"), "{report}");
        let notices = fixture.team.drain_external_notices().join("\n");
        assert!(notices.contains("team_audit_dispatch"), "{notices}");
        assert!(notices.contains("new reviewer_id"), "{notices}");

        // A later team_agent_done from the lead never replaces the failure's
        // reason, whether it is refused or accepted.
        let _ = fixture
            .team
            .agent_done(&audit.id, "All good, no findings.".into(), false)
            .await;
        let after = fixture.team.worker(&audit.id).await.expect("the audit");
        let report = after.report.clone().unwrap_or_default();
        assert!(report.starts_with("Audit failed:"), "{report}");
        assert_eq!(after.status, WorkerStatus::Failed);
        fixture.team.shutdown().await;
    })
    .await;
}

/// A Claude Code audit whose agent is registered and whose transcript is
/// written; with `ended`, the agent handed back and Claude Code flagged it
/// finished. No watcher pass has run (plan 7f1db4c0).
async fn registered_claude_audit(
    fixture: &RoutingFixture,
    target_id: &str,
    audit_id: &str,
    ended: bool,
) -> (WorkerRecord, tempfile::TempDir) {
    let audit = claude_audit_in(fixture, target_id, audit_id).await;
    let projects = tempfile::tempdir().expect("projects folder");
    fixture
        .team
        .agent_watch
        .set_projects_root_for_test(projects.path().to_path_buf());
    let transcript = std::fs::canonicalize(projects.path())
        .expect("canonical projects folder")
        .join("D--proj")
        .join("session1")
        .join("subagents")
        .join("agent-a1b2c3.jsonl");
    write_agent_transcript(&transcript, FINISHED_TRANSCRIPT);
    // Registered as the gated WorktreeCreate claim does (team_agent_started
    // refuses an audit's agent).
    fixture
        .team
        .update_worker(audit_id, |worker| {
            worker.claude_agent_id = Some("a1b2c3".into());
            worker.launch_token = None;
        })
        .await;
    fixture.team.drain_external_notices();
    if ended {
        append_agent_jsonl(&transcript, FINISHED_HANDBACK);
        std::fs::write(
            transcript.with_extension("meta.json"),
            "{\"agentType\":\"mnemo:mnemo-audit\",\"finished\":true}",
        )
        .expect("meta");
    }
    let audit = fixture.team.worker(&audit.id).await.expect("the audit");
    assert_eq!(audit.status, WorkerStatus::Working, "{audit:?}");
    assert!(audit.claude_agent_id.is_some(), "{audit:?}");
    (audit, projects)
}

/// Evidence linking audit `audit_id`.
fn linking_evidence(audit_id: &str) -> ReviewEvidence {
    ReviewEvidence {
        independent_reviewer_id: Some(audit_id.to_string()),
        audit_adjudication: Some("accepted: no findings".into()),
        ..evidence()
    }
}

fn audit_finished_notices(team: &TeamRuntime, audit_id: &str) -> Vec<String> {
    team.drain_external_notices()
        .into_iter()
        .filter(|notice| notice.contains(audit_id) && notice.contains("finished its read-only audit"))
        .collect()
}

#[tokio::test]
async fn an_ended_audit_agent_can_be_linked_before_the_watcher_pass() {
    crate::mnemo2::test_budget::within_budget("an_ended_audit_agent_can_be_linked_before_the_watcher_pass", async move {
        let fixture =
            agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
        assert!(fixture.team.attach_external_lead());
        let (audit, _projects) = registered_claude_audit(&fixture, "linktgt0013", "linkaudit13", true).await;
        let target = audit.audit_target.clone().expect("the target");
        fixture
            .team
            .review(&target, "reviewed with the audit".into(), Vec::new(), linking_evidence(&audit.id))
            .await
            .expect("the ended audit is linked without a watcher pass");
        let reviewed = fixture.team.worker(&target).await.expect("the target");
        let linked = reviewed.review.as_ref().and_then(|review| review.evidence.as_ref());
        assert_eq!(
            linked.and_then(|evidence| evidence.independent_reviewer_id.as_deref()),
            Some(audit.id.as_str())
        );
        let audit = fixture.team.worker(&audit.id).await.expect("the audit");
        assert!(audit.report_delivered, "{audit:?}");
        assert_eq!(audit.report.as_deref(), Some("Committed abc1234; the tests pass."));
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_running_audit_agent_is_still_refused() {
    crate::mnemo2::test_budget::within_budget("a_running_audit_agent_is_still_refused", async move {
        let fixture =
            agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
        assert!(fixture.team.attach_external_lead());
        let (audit, _projects) = registered_claude_audit(&fixture, "runtgt00014", "runaudit14", false).await;
        let target = audit.audit_target.clone().expect("the target");
        let refused = fixture
            .team
            .review(&target, "reviewed with the audit".into(), Vec::new(), linking_evidence(&audit.id))
            .await
            .expect_err("a running audit is not linked");
        assert_eq!(
            refused,
            "the audit worker 'runaudit14' is Working, not completed; let it finish before linking it"
        );
        let audit = fixture.team.worker(&audit.id).await.expect("the audit");
        assert_eq!(audit.status, WorkerStatus::Working, "{audit:?}");
        assert!(audit_finished_notices(&fixture.team, &audit.id).is_empty());
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_finished_notice_is_sent_once_when_the_watcher_pass_follows() {
    crate::mnemo2::test_budget::within_budget("the_finished_notice_is_sent_once_when_the_watcher_pass_follows", async move {
        let fixture =
            agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
        assert!(fixture.team.attach_external_lead());
        let (audit, _projects) = registered_claude_audit(&fixture, "oncetgt0015", "onceaudit15", true).await;
        let target = audit.audit_target.clone().expect("the target");
        fixture
            .team
            .review(&target, "reviewed with the audit".into(), Vec::new(), linking_evidence(&audit.id))
            .await
            .expect("the ended audit is linked");
        let mut sent = audit_finished_notices(&fixture.team, &audit.id);
        fixture.team.agent_watch_tick().await;
        fixture.team.agent_watch_tick().await;
        sent.extend(audit_finished_notices(&fixture.team, &audit.id));
        assert_eq!(sent.len(), 1, "{sent:?}");
        fixture.team.shutdown().await;
    })
    .await;
}

/// A team with one pool worker whose single commit writes `files`, and a
/// `.coding/checks.toml` whose only command is a program that does not exist: a
/// run of it fails, a skip never runs it.
async fn docs_skip_fixture(id: &str, files: &[(&str, &str)]) -> SkipFixture {
    paths_skip_fixture(id, "commands = [\"mnemo-no-such-tool --version\"]\n", files).await
}

type SkipFixture = (
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<TeamRuntime>,
    String,
    TestGit,
);

/// [`docs_skip_fixture`] with the given `.coding/checks.toml`.
async fn paths_skip_fixture(id: &str, checks_toml: &str, files: &[(&str, &str)]) -> SkipFixture {
    let git = TestGit::fake();
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&git, root.path());
    std::fs::create_dir_all(root.path().join(".coding")).expect("coding dir");
    std::fs::write(root.path().join(".coding/checks.toml"), checks_toml).expect("checks.toml");
    let team = Arc::new(open_test_team(&git, root.path(), state.path(), Vec::new()).await);
    let worker = provision_pool_worker(&team, id).await;
    if !files.is_empty() {
        git.commit_files(&worker.worktree, "worker change", files);
    }
    team.update_worker(&worker.id, |current| {
        current.status = WorkerStatus::Completed;
    })
    .await;
    (root, state, team, worker.id, git)
}
/// A worker whose diff changes Markdown files only records every command as
/// passed without running it: the command here would fail if it ran.
#[tokio::test]
async fn a_docs_only_worker_records_skipped_checks_without_running_them() {
    crate::mnemo2::test_budget::within_budget("a_docs_only_worker_records_skipped_checks_without_running_them", async move {
        let (_root, _state, team, id, _git) = docs_skip_fixture(
            "docsSkip01",
            &[("README.md", "changed\n"), ("docs/NOTES.MD", "new\n")],
        )
        .await;
        let (notice, checks, tip) = run_worker_checks_for_test(&team, &id).await;
        assert_eq!(checks.len(), 1, "{checks:?}");
        assert_eq!(checks[0].name, "mnemo-no-such-tool --version");
        assert_eq!(checks[0].status, "passed", "{checks:?}");
        assert_eq!(
            checks[0].detail.as_deref(),
            Some("skipped: documentation-only change (no code changed)")
        );
        assert_eq!(checks[0].tip, tip, "recorded at the worker tip");
        assert!(notice.contains("SKIPPED"), "{notice}");
        assert!(notice.contains("documentation-only"), "{notice}");
        assert!(notice.contains("1 passed, 0 failed"), "{notice}");
        team.shutdown().await;
    })
    .await;
}

/// Only a check run Mnemo itself finished and recorded is reported as the
/// worker's `check_run`: a check the lead recorded by hand is not.
#[tokio::test]
async fn reconcile_view_reports_only_a_run_mnemo_finished() {
    crate::mnemo2::test_budget::within_budget("reconcile_view_reports_only_a_run_mnemo_finished", async move {
        let (_root, _state, team, id, _git) = docs_skip_fixture(
            "docsRun01",
            &[("README.md", "changed\n")],
        )
        .await;
        let tip = {
            let worker = team.worker(&id).await.expect("worker");
            phase3::tip(&*team.git, &worker.worktree).await.expect("worker tip")
        };
        let recorded = team
            .handle_lead_host_tool(
                "team_check",
                json!({"worker_id": id, "name": "cargo test", "status": "passed"}),
            )
            .await;
        assert!(recorded.success, "{}", recorded.output);
        let in_view = |view: &Value| {
            view["workers"]
                .as_array()
                .and_then(|workers| {
                    workers.iter().find(|worker| worker["id"] == id.as_str()).cloned()
                })
                .expect("the worker in the view")
        };
        let before = in_view(&team.reconcile_view().await);
        assert!(
            before["check_run"].is_null(),
            "a hand-recorded check leaves no finished run: {before}"
        );
        let (_notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
        assert_eq!(checks.len(), 2, "{checks:?}");
        assert!(
            checks.iter().any(|check| check.name == "mnemo-no-such-tool --version"),
            "{checks:?}"
        );
        let after = in_view(&team.reconcile_view().await);
        assert_eq!(after["check_run"]["tip"], tip.as_str(), "{after}");
        assert_eq!(after["check_run"]["passed"], 1, "{after}");
        assert_eq!(after["check_run"]["failed"], 0, "{after}");
        assert!(after["check_run"]["finished_ms"].as_u64().is_some(), "{after}");
        team.shutdown().await;
    })
    .await;
}

/// One code file among Markdown changes runs every command.
// Real-git tier: the check run spawns its commands (PowerShell on Windows), real processes that do not fit the budget in the parallel run.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_worker_with_one_code_file_runs_every_check() {
    let (_root, _state, team, id, _git) = docs_skip_fixture(
        "docsSkip02",
        &[("README.md", "changed\n"), ("src/lib.rs", "fn a() {}\n")],
    )
    .await;
    let (notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    assert_eq!(checks.len(), 1, "{checks:?}");
    assert_eq!(checks[0].status, "failed", "the command really ran: {checks:?}");
    assert!(
        !checks[0].detail.as_deref().unwrap_or("").contains("skipped"),
        "{checks:?}"
    );
    assert!(!notice.contains("SKIPPED"), "{notice}");
    team.shutdown().await;
}

const CARGO_CMD: &str = "mnemo-no-such-cargo --version";
const NPM_CMD: &str = "mnemo-no-such-npm --version";
const SKIPPED_NO_PATH_DETAIL: &str = "skipped: no changed file matches its paths";

/// A `.coding/checks.toml` with a cargo-like and an npm-like command (neither
/// program exists, so a run fails and a skip is visible), each with its paths.
fn two_command_checks() -> String {
    format!(
        "commands = [\"{CARGO_CMD}\", \"{NPM_CMD}\"]\n[paths]\n\"{CARGO_CMD}\" = [\"src/**\", \"Cargo.toml\"]\n\"{NPM_CMD}\" = [\"mnemo2/**\", \"package.json\"]\n"
    )
}

fn check_named<'a>(checks: &'a [WorkerCheck], name: &str) -> &'a WorkerCheck {
    checks.iter().find(|check| check.name == name).expect("the check")
}

/// A change under mnemo2/ only skips the cargo command and still runs npm.
// Real-git tier: the check run spawns its commands (PowerShell on Windows), real processes that do not fit the budget in the parallel run.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_frontend_only_change_skips_the_cargo_commands() {
    let (_root, _state, team, id, _git) = paths_skip_fixture(
        "pathSkip01",
        &two_command_checks(),
        &[("mnemo2/src/app.ts", "export {};\n")],
    )
    .await;
    let (notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    assert_eq!(checks.len(), 2, "{checks:?}");
    let cargo = check_named(&checks, CARGO_CMD);
    assert_eq!(cargo.status, "passed", "{checks:?}");
    assert_eq!(cargo.detail.as_deref(), Some(SKIPPED_NO_PATH_DETAIL));
    let npm = check_named(&checks, NPM_CMD);
    assert_eq!(npm.status, "failed", "the npm command really ran: {checks:?}");
    assert!(notice.contains("SKIPPED"), "{notice}");
    assert!(notice.contains(&format!("{CARGO_CMD}: {SKIPPED_NO_PATH_DETAIL}")), "{notice}");
    team.shutdown().await;
}

/// A change under src/ only skips the npm command and still runs cargo.
// Real-git tier: the check run spawns its commands (PowerShell on Windows), real processes that do not fit the budget in the parallel run.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_rust_only_change_skips_the_npm_commands() {
    let (_root, _state, team, id, _git) = paths_skip_fixture(
        "pathSkip02",
        &two_command_checks(),
        &[("src/lib.rs", "fn a() {}\n")],
    )
    .await;
    let (_notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    let npm = check_named(&checks, NPM_CMD);
    assert_eq!(npm.status, "passed", "{checks:?}");
    assert_eq!(npm.detail.as_deref(), Some(SKIPPED_NO_PATH_DETAIL));
    assert_eq!(check_named(&checks, CARGO_CMD).status, "failed", "{checks:?}");
    team.shutdown().await;
}

/// A changed file no command lists (and that is not Markdown) runs everything.
// Real-git tier: the check run spawns its commands (PowerShell on Windows), real processes that do not fit the budget in the parallel run.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn an_unknown_file_runs_every_command() {
    let (_root, _state, team, id, _git) = paths_skip_fixture(
        "pathSkip03",
        &two_command_checks(),
        &[("mnemo2/src/app.ts", "export {};\n"), ("tools/odd.bin", "x\n")],
    )
    .await;
    let (notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    assert_eq!(checks.len(), 2, "{checks:?}");
    assert!(
        checks.iter().all(|check| check.status == "failed"),
        "both commands really ran: {checks:?}"
    );
    assert!(!notice.contains("SKIPPED"), "{notice}");
    team.shutdown().await;
}

/// A command with no [paths] entry runs whatever changed.
// Real-git tier: the check run spawns its commands (PowerShell on Windows), real processes that do not fit the budget in the parallel run.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_command_without_paths_always_runs() {
    const THIRD: &str = "mnemo-no-such-third --version";
    let toml = format!(
        "commands = [\"{CARGO_CMD}\", \"{NPM_CMD}\", \"{THIRD}\"]\n[paths]\n\"{CARGO_CMD}\" = [\"src/**\"]\n\"{THIRD}\" = [\"web/**\"]\n"
    );
    let (_root, _state, team, id, _git) =
        paths_skip_fixture("pathSkip05", &toml, &[("web/a.js", "export {};\n")]).await;
    let (_notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    let cargo = check_named(&checks, CARGO_CMD);
    assert_eq!(cargo.detail.as_deref(), Some(SKIPPED_NO_PATH_DETAIL), "{checks:?}");
    assert_eq!(check_named(&checks, THIRD).status, "failed", "it matched: {checks:?}");
    assert_eq!(check_named(&checks, NPM_CMD).status, "failed", "no entry: it ran: {checks:?}");
    team.shutdown().await;
}

/// The lead's own run ignores [paths]: every command runs.
// Real-git tier: the check run spawns its commands (PowerShell on Windows), real processes that do not fit the budget in the parallel run.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_lead_run_ignores_paths() {
    let (_root, _state, team, _id, _git) =
        paths_skip_fixture("pathSkip06", &two_command_checks(), &[]).await;
    let mut notices = team.signals.subscribe();
    team.run_checks_tool(None).await.expect("the lead run starts");
    let notice = next_notice(&mut notices, "Mnemo ran the checks on ").await;
    assert!(notice.contains(&format!("FAIL {CARGO_CMD}")), "{notice}");
    assert!(notice.contains(&format!("FAIL {NPM_CMD}")), "{notice}");
    assert!(!notice.contains("SKIPPED"), "{notice}");
    team.shutdown().await;
}

/// A malformed [paths] table is ignored, every command runs, and the notice
/// says so.
// Real-git tier: the check run spawns its commands (PowerShell on Windows), real processes that do not fit the budget in the parallel run.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_malformed_paths_table_runs_everything_and_says_so() {
    let toml = format!(
        "commands = [\"{CARGO_CMD}\", \"{NPM_CMD}\"]\n[paths]\n\"{CARGO_CMD}\" = \"src/**\"\n\"{NPM_CMD}\" = [\"mnemo2/**\"]\n"
    );
    let (_root, _state, team, id, _git) =
        paths_skip_fixture("pathSkip07", &toml, &[("src/lib.rs", "fn a() {}\n")]).await;
    let (notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    assert!(
        checks.iter().all(|check| check.status == "failed"),
        "every command really ran: {checks:?}"
    );
    assert_eq!(notice.matches("malformed").count(), 1, "{notice}");
    assert!(notice.contains("[paths]"), "{notice}");
    team.shutdown().await;
}

/// A worker with no change since the diff base is not documentation-only.
// Real-git tier: the check run spawns its commands (PowerShell on Windows), real processes that do not fit the budget in the parallel run.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn an_empty_diff_runs_the_checks() {
    let (_root, _state, team, id, _git) = docs_skip_fixture("docsSkip03", &[]).await;
    let (notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    assert_eq!(checks.len(), 1, "{checks:?}");
    assert_eq!(checks[0].status, "failed", "the command really ran: {checks:?}");
    assert!(!notice.contains("SKIPPED"), "{notice}");
    team.shutdown().await;
}

/// A Mnemo restart keeps the run's floor: the previous run's hand-back does
/// not finish the run the lead continued before the restart (plan 3a8c46ab).
#[tokio::test]
async fn a_restart_keeps_the_run_floor_so_an_old_handback_does_not_finish() {
    crate::mnemo2::test_budget::within_budget("a_restart_keeps_the_run_floor_so_an_old_handback_does_not_finish", async move {
        let (fixture, projects, transcript) = agent_watch_fixture("agentFloor01").await;
        let team = &fixture.team;
        write_agent_transcript(&transcript, FINISHED_TRANSCRIPT);
        assert!(start_agent(team, "agentFloor01", serde_json::json!({})).await.success);
        team.drain_external_notices();
        append_agent_jsonl(&transcript, FINISHED_HANDBACK);
        std::fs::write(transcript.with_extension("meta.json"), "{\"finished\":true}").expect("meta");
        team.agent_watch_tick().await;
        let worker = team.worker("agentFloor01").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Completed);
        assert_eq!(worker.turns, 1);
        assert_eq!(finished_notices(team, "agentFloor01").len(), 1);
        // The lead continues the agent: the current run starts at the
        // transcript's length now, and the record keeps that floor.
        continue_agent(team, "agentFloor01").await;
        let floor = std::fs::metadata(&transcript).expect("transcript").len();
        let worker = team.worker("agentFloor01").await.expect("worker");
        assert_eq!(
            worker.claude_agent_run_floor,
            Some(floor),
            "the run's floor is on the record"
        );
        // A Mnemo restart: the team comes back from its saved team.json.
        let state_dir = team.state_dir().to_path_buf();
        let root = team.workspace_root.clone();
        team.shutdown().await;
        let saved = std::fs::read_to_string(state_dir.join("team.json")).expect("team.json");
        assert!(saved.contains("\"claude_agent_run_floor\""), "{saved}");
        let persisted = TeamPersistence::new(&state_dir)
            .load()
            .expect("load the ledger")
            .expect("a saved ledger");
        let record = persisted
            .workers
            .into_iter()
            .find(|worker| worker.id == "agentFloor01")
            .expect("the saved worker");
        assert_eq!(
            record.claude_agent_run_floor,
            Some(floor),
            "the floor survives the save"
        );
        let state = tempfile::tempdir().expect("state");
        let config = tempfile::tempdir().expect("config");
        let _projects_root = ThreadProjectsRoot::set(projects.path());
        let reopened = open_test_team_with_config(&fixture.git, &root, state.path(), vec![record], config.path()).await;
        assert!(reopened.attach_external_lead());
        // The previous run's hand-back is still in the transcript and the meta
        // flag still says finished: the current run is not finished by either.
        reopened.agent_watch_tick().await;
        let worker = reopened.worker("agentFloor01").await.expect("worker");
        assert!(
            matches!(worker.status, WorkerStatus::Working | WorkerStatus::Fixing),
            "{:?}",
            worker.status
        );
        assert_eq!(worker.turns, 1);
        assert!(
            finished_notices(&reopened, "agentFloor01").is_empty(),
            "the previous run's report did not finish it"
        );
        append_agent_line(&transcript, "Running the tests again.");
        reopened.agent_watch_tick().await;
        assert_eq!(
            reopened.worker("agentFloor01").await.expect("worker").status,
            WorkerStatus::Working
        );
        // The new run's own hand-back finishes it, with its message.
        append_agent_jsonl(&transcript, &handback_line("toolu_h2", "Second run: tests pass."));
        reopened.agent_watch_tick().await;
        let worker = reopened.worker("agentFloor01").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Completed);
        assert_eq!(worker.turns, 2);
        assert_eq!(worker.report.as_deref(), Some("Second run: tests pass."));
        assert_eq!(finished_notices(&reopened, "agentFloor01").len(), 1);
        reopened.shutdown().await;
    })
    .await;
}

// --- plan 55ffe93e step 3: the launch sweep keeps the audit gate ---

#[tokio::test]
async fn the_launch_sweep_leaves_an_unclaimed_audit_alone() {
    crate::mnemo2::test_budget::within_budget("the_launch_sweep_leaves_an_unclaimed_audit_alone", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let team = &fixture.team;
        let audit = claude_audit_in(&fixture, "tgtsweep01", "sweepaudit01").await;
        assert!(super::agent_watch::waits_for_local_agent(&audit), "{audit:?}");
        let projects = tempfile::tempdir().expect("projects folder");
        team.agent_watch
            .set_projects_root_for_test(projects.path().to_path_buf());
        // A transcript that names the audit's branch, as its prompt does, but
        // no gated WorktreeCreate claim handed the agent the checkout.
        let transcript = std::fs::canonicalize(projects.path())
            .expect("canonical projects folder")
            .join("D--proj")
            .join("session1")
            .join("subagents")
            .join("agent-rogue42.jsonl");
        let prompt = format!(
            "Audit below.\nYou run in your own checkout of this project on branch {}; change nothing.",
            audit.branch
        );
        write_agent_transcript(
            &transcript,
            &format!(
                "{}\n",
                json!({"type": "user", "message": {"role": "user", "content": prompt}})
            ),
        );
        let mut notices = team.signals.subscribe();
        team.drain_external_notices();
        let since = super::agent_watch::agent_since_ms(&audit);
        team.sweep_launched_agents().await;
        team.sweep_launched_agents_at(since + super::agent_watch::UNFOUND_AGENT_MS).await;
        team.sweep_launched_agents_at(since + 2 * super::agent_watch::UNFOUND_AGENT_MS).await;
        let after = team.worker("sweepaudit01").await.expect("the audit");
        assert!(after.claude_agent_id.is_none(), "{after:?}");
        assert!(after.launch_token.is_some(), "the launch prompt is not spent");
        assert!(super::agent_watch::waits_for_local_agent(&after));
        assert!(count_notices(&mut notices, "sweepaudit01").is_empty());
        assert!(
            team.drain_external_notices()
                .iter()
                .all(|notice| !notice.contains("sweepaudit01")),
            "no notice for the audit"
        );
        team.shutdown().await;
    })
    .await;
}

// --- plan cda8cd3c step 2: a second agent audit continues the same agent ---

/// The first audit agent's report, as its hand-back in
/// [`FINISHED_HANDBACK`] gives it.
const FIRST_AGENT_REPORT: &str = "Committed abc1234; the tests pass.";

/// A worker audited once by a Claude Code agent that reported, whose audit was
/// then closed (used by a review) and whose fix moved its tip: the state a
/// second audit is dispatched in. Returns the closed first audit, the agent's
/// transcript and the projects folder that holds it.
async fn first_agent_audit_then_fix(
    fixture: &RoutingFixture,
    target_id: &str,
    audit_id: &str,
) -> (WorkerRecord, std::path::PathBuf, tempfile::TempDir) {
    let (audit, projects) = registered_claude_audit(fixture, target_id, audit_id, true).await;
    fixture.team.agent_watch_tick().await;
    let first = fixture.team.worker(audit_id).await.expect("the first audit");
    assert_eq!(first.status, WorkerStatus::Completed, "{first:?}");
    assert_eq!(first.report.as_deref(), Some(FIRST_AGENT_REPORT));
    let transcript = std::path::PathBuf::from(
        first
            .claude_agent_transcript
            .clone()
            .expect("the watcher recorded the agent's transcript"),
    );
    // A review used it: closed, its pool checkout given back.
    fixture.team.close_used_audit(audit_id).await;
    let closed = fixture.team.worker(audit_id).await.expect("the first audit");
    assert_eq!(closed.status, WorkerStatus::Stopped, "{closed:?}");
    // The fix round moves the target's tip.
    let target = fixture
        .team
        .worker(audit.audit_target.as_deref().expect("the target"))
        .await
        .expect("the target");
    fixture
        .git
        .commit_files(&target.worktree, "fix the finding", &[("fix.txt", "fixed\n")]);
    fixture.team.drain_external_notices();
    (closed, transcript, projects)
}

/// A second `team_audit_dispatch` of `first`'s target from the external lead.
async fn second_audit_answer(fixture: &RoutingFixture, first: &WorkerRecord, audit_id: &str) -> ToolResult {
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_audit_dispatch",
            json!({
                "worker_id": first.audit_target.clone().expect("the target"),
                "reviewer_id": audit_id,
            }),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    answer
}

#[tokio::test]
async fn a_second_agent_audit_continues_the_same_agent() {
    crate::mnemo2::test_budget::within_budget("a_second_agent_audit_continues_the_same_agent", async move {
        let fixture =
            agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
        assert!(fixture.team.attach_external_lead());
        let (first, transcript, _projects) =
            first_agent_audit_then_fix(&fixture, "conttgt0021", "auditone21").await;
        let answer = second_audit_answer(&fixture, &first, "audittwo22").await;
        let data = answer.data.as_ref().expect("the answer data");
        assert_eq!(data["continuation"], json!("continues audit auditone21"), "{data}");
        assert!(data["claude_agent"].is_null(), "no launch block: {data}");
        let block = &data["continue_agent"];
        assert_eq!(block["continue_agent"], json!("a1b2c3"), "{data}");
        assert!(!answer.output.contains("Mnemo launch token"), "{}", answer.output);
        assert!(
            answer.output.contains("SendMessage to a1b2c3 with this message; do not launch a new agent"),
            "{}",
            answer.output
        );
        let receipt: Value =
            serde_json::from_str(answer.output.lines().next().expect("the answer's JSON line"))
                .expect("the receipt JSON");
        assert_eq!(receipt.pointer("/result/continue_agent/continue_agent"), Some(&json!("a1b2c3")));
        assert_eq!(receipt.pointer("/result/continuation"), Some(&json!("continues audit auditone21")));

        let second = fixture.team.worker("audittwo22").await.expect("the follow-up audit");
        assert_eq!(second.audit_previous.as_deref(), Some("auditone21"), "{second:?}");
        assert_eq!(second.claude_agent_id.as_deref(), Some("a1b2c3"), "{second:?}");
        assert_eq!(second.claude_agent.as_deref(), Some("opus"));
        assert_eq!(second.status, WorkerStatus::Working);
        assert!(second.launch_token.is_none(), "nothing is launched: {second:?}");
        assert!(!super::agent_watch::waits_for_local_agent(&second), "{second:?}");
        let floor = std::fs::metadata(&transcript).expect("the transcript").len();
        assert_eq!(second.claude_agent_run_floor, Some(floor), "{second:?}");
        assert_ne!(second.audit_tip, first.audit_tip, "a new record at the new tip");

        // The message names only the new checkout; the brief is in the file.
        let message = block["message"].as_str().expect("the message");
        let checkout = second.worktree.display().to_string();
        assert!(message.contains(&format!("Your checkout for this audit is {checkout}")), "{message}");
        assert!(message.contains("Ignore your working directory"), "{message}");
        assert!(message.contains(&format!("Read this project's files only under {checkout}")), "{message}");
        let file = super::dispatch::agent_prompt_file(&fixture.team.workspace_root, "audittwo22");
        assert!(message.contains(&file.display().to_string()), "{message}");
        let full = std::fs::read_to_string(&file).expect("the prompt file");
        assert!(full.contains("# Follow-up read-only audit"), "{full}");
        assert!(full.contains(FIRST_AGENT_REPORT), "its own earlier report: {full}");
        assert!(full.contains(&format!("Read this project's files only under {checkout}")), "{full}");
        assert!(!full.contains("IMPLEMENTER SUMMARY"), "never the implementer's report: {full}");
        assert!(!full.contains("message_parent"), "an agent reports in its final message: {full}");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_continued_audit_agent_finishes_the_new_record_only() {
    crate::mnemo2::test_budget::within_budget("a_continued_audit_agent_finishes_the_new_record_only", async move {
        let fixture =
            agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
        assert!(fixture.team.attach_external_lead());
        let (first, transcript, _projects) =
            first_agent_audit_then_fix(&fixture, "conttgt0023", "auditone23").await;
        second_audit_answer(&fixture, &first, "audittwo24").await;
        // The earlier run's hand-back and finished flag are still in the
        // transcript: they do not finish the follow-up.
        fixture.team.agent_watch_tick().await;
        let second = fixture.team.worker("audittwo24").await.expect("the follow-up");
        assert_eq!(second.status, WorkerStatus::Working, "{second:?}");
        assert!(!second.report_delivered, "{second:?}");

        // The lead's SendMessage continues the agent; its new report finishes
        // the follow-up audit.
        append_agent_line(&transcript, "Checking the earlier findings.");
        append_agent_jsonl(&transcript, &handback_line("toolu_h2", "Follow-up: the finding is fixed."));
        fixture.team.agent_watch_tick().await;
        let second = fixture.team.worker("audittwo24").await.expect("the follow-up");
        assert_eq!(second.status, WorkerStatus::Completed, "{second:?}");
        assert!(second.report_delivered, "{second:?}");
        assert!(second.audit_violation.is_none(), "{second:?}");
        assert_eq!(second.report.as_deref(), Some("Follow-up: the finding is fixed."));

        // The earlier audit keeps its report and stays closed.
        for _ in 0..2 {
            let earlier = fixture.team.worker("auditone23").await.expect("the earlier audit");
            assert_eq!(earlier.status, WorkerStatus::Stopped, "{earlier:?}");
            assert_eq!(earlier.report.as_deref(), Some(FIRST_AGENT_REPORT));
            assert_eq!(earlier.turns, first.turns);
            fixture.team.agent_watch_tick().await;
        }
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_missing_agent_transcript_falls_back_to_a_fresh_launch() {
    crate::mnemo2::test_budget::within_budget("a_missing_agent_transcript_falls_back_to_a_fresh_launch", async move {
        let fixture =
            agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
        assert!(fixture.team.attach_external_lead());
        let (first, transcript, _projects) =
            first_agent_audit_then_fix(&fixture, "conttgt0025", "auditone25").await;
        std::fs::remove_file(&transcript).expect("remove the transcript");
        let answer = second_audit_answer(&fixture, &first, "audittwo26").await;
        let data = answer.data.as_ref().expect("the answer data");
        let said = data["continuation"].as_str().expect("the continuation line");
        assert!(said.starts_with("fresh audit ("), "{said}");
        assert!(said.contains("transcript is missing"), "{said}");
        assert!(data.get("continue_agent").is_none(), "{data}");
        let block = &data["claude_agent"];
        assert_eq!(block["subagent_type"], json!(super::record::AUDIT_SUBAGENT_TYPE), "{data}");
        let prompt = block["prompt"].as_str().expect("the launch prompt");
        assert!(prompt.starts_with("Mnemo launch token: mnemo-launch-"), "{prompt}");
        let second = fixture.team.worker("audittwo26").await.expect("the audit");
        assert!(second.audit_previous.is_none(), "{second:?}");
        assert!(second.claude_agent_id.is_none(), "{second:?}");
        assert!(super::agent_watch::waits_for_local_agent(&second), "{second:?}");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_continued_audit_checks_its_new_checkout() {
    crate::mnemo2::test_budget::within_budget("the_continued_audit_checks_its_new_checkout", async move {
        let fixture =
            agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
        assert!(fixture.team.attach_external_lead());
        let (first, transcript, _projects) =
            first_agent_audit_then_fix(&fixture, "conttgt0027", "auditone27").await;
        second_audit_answer(&fixture, &first, "audittwo28").await;
        let second = fixture.team.worker("audittwo28").await.expect("the follow-up");
        std::fs::write(second.worktree.join("sneaky.txt"), "written by the audit").expect("write");
        append_agent_jsonl(&transcript, &handback_line("toolu_h2", "No findings."));
        fixture.team.agent_watch_tick().await;
        let failed = fixture.team.worker("audittwo28").await.expect("the follow-up");
        assert_eq!(failed.status, WorkerStatus::Failed, "{failed:?}");
        let violation = failed.audit_violation.clone().expect("the read-only check failed");
        assert!(violation.contains("sneaky.txt"), "{violation}");
        assert!(violation.contains(&second.worktree.display().to_string()), "{violation}");
        let earlier = fixture.team.worker("auditone27").await.expect("the earlier audit");
        assert!(earlier.audit_violation.is_none(), "{earlier:?}");
        assert_eq!(earlier.status, WorkerStatus::Stopped);
        fixture.team.shutdown().await;
    })
    .await;
}


// --- plan 194c2961: a continued audit's cost counts only its own run ---

/// One assistant message carrying `usage`, as Claude Code writes it: a distinct
/// `id` so the watcher counts it once, on a priced model.
fn costed_agent_line(id: &str, input: u64, output: u64) -> String {
    serde_json::json!({
        "type": "assistant",
        "message": {
            "id": id,
            "model": "claude-opus-5-5",
            "role": "assistant",
            "content": [{"type": "text", "text": "checking the earlier findings"}],
            "usage": {"input_tokens": input, "output_tokens": output},
        },
    })
    .to_string()
        + "\n"
}

#[tokio::test]
async fn a_continued_audit_counts_only_its_own_cost() {
    crate::mnemo2::test_budget::within_budget("a_continued_audit_counts_only_its_own_cost", async move {
        let fixture =
            agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
        assert!(fixture.team.attach_external_lead());
        let (first, transcript, _projects) =
            first_agent_audit_then_fix(&fixture, "costtgt0031", "costone31").await;
        // The earlier audit's run reported usage of its own: it lies before the
        // continuation point, so it belongs to the earlier record alone.
        append_agent_jsonl(&transcript, &costed_agent_line("msg_earlier", 1_000, 2_000));
        let earlier_before = fixture.team.worker("costone31").await.expect("the earlier audit");
        second_audit_answer(&fixture, &first, "costtwo32").await;
        let second = fixture.team.worker("costtwo32").await.expect("the follow-up");
        assert_eq!(
            second.claude_agent_run_floor,
            Some(std::fs::metadata(&transcript).expect("the transcript").len()),
            "{second:?}"
        );
        assert_eq!(
            second.claude_agent_cost_floor,
            Some(std::fs::metadata(&transcript).expect("the transcript").len()),
            "{second:?}"
        );

        // What the continued agent spent on the follow-up: written past the
        // continuation point.
        append_agent_jsonl(&transcript, &costed_agent_line("msg_follow_up", 100, 200));
        fixture.team.agent_watch_tick().await;

        let second = fixture.team.worker("costtwo32").await.expect("the follow-up");
        // 100 x 4 + 200 x 20 micro-USD: the appended message alone, never the
        // earlier audit's 1000 x 4 + 2000 x 20 on top of it.
        assert_eq!(second.agent_cost_micros, Some(4_400), "{second:?}");
        let agent = status_agent(&fixture.team, "costtwo32").await;
        assert_eq!(agent["tokens"], serde_json::json!(300), "{agent}");
        assert_eq!(agent["tool_calls"], serde_json::json!(0), "{agent}");
        assert_eq!(agent["cost_micros"], serde_json::json!(4_400), "{agent}");

        // The earlier audit's figures are unchanged.
        let earlier = fixture.team.worker("costone31").await.expect("the earlier audit");
        assert_eq!(earlier.status, WorkerStatus::Stopped, "{earlier:?}");
        assert_eq!(earlier.agent_cost_micros, earlier_before.agent_cost_micros, "{earlier:?}");
        fixture.team.shutdown().await;
    })
    .await;
}

#[test]
fn an_old_record_loads_without_a_cost_floor() {
    crate::mnemo2::test_budget::within_budget_sync("an_old_record_loads_without_a_cost_floor", move || {
        // A record written before plan 194c2961 carries no cost floor: it loads
        // with the whole transcript counted, as a fix round or a resume needs.
        let mut record = cleanup_worker(
            "olditem29",
            "wt/agent-olditem2",
            std::path::Path::new("worktree"),
            WorkerStatus::Stopped,
        );
        record.claude_agent_run_floor = Some(4_096);
        let mut json = serde_json::to_value(&record).expect("a record");
        assert!(json.get("claude_agent_cost_floor").is_none(), "absent while None: {json}");
        let old: WorkerRecord = serde_json::from_value(json.clone()).expect("an old record loads");
        assert!(old.claude_agent_cost_floor.is_none(), "{old:?}");
        assert_eq!(old.claude_agent_run_floor, Some(4_096), "the run floor is untouched");

        // A continued audit's floor round-trips.
        record.claude_agent_cost_floor = Some(4_096);
        json = serde_json::to_value(&record).expect("a record");
        assert_eq!(json["claude_agent_cost_floor"], serde_json::json!(4_096), "{json}");
        let continued: WorkerRecord =
            serde_json::from_value(json).expect("the continued record loads");
        assert_eq!(continued.claude_agent_cost_floor, Some(4_096), "{continued:?}");
    });
}
