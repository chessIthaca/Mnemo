//! Pricing, review evidence and lanes, the merge gate, high-risk dispatch, team_status/tool answers, the dispatch schema, the findings ledger and the audit lifecycle.
use super::*;
#[test]
fn pricing_uses_uncached_input_cached_input_and_output_rates() {
    crate::mnemo2::test_budget::within_budget_sync("pricing_uses_uncached_input_cached_input_and_output_rates", move || {
        let pricing = Arc::new(std::sync::RwLock::new(vec![mnemo::config::PricingEntry {
            model: "scripted-a".into(),
            input_per_1m: 2.0,
            output_per_1m: 10.0,
            cached_per_1m: 1.0,
        }]));
        assert_eq!(
            usage_cost_micros(&pricing, Some("scripted-a"), 100, 25, 10),
            Some(275)
        );
        assert_eq!(
            usage_cost_micros(&pricing, Some("test/scripted-a"), 100, 25, 10),
            Some(275)
        );
        assert_eq!(
            usage_cost_micros(&pricing, Some("unpriced"), 100, 25, 10),
            None
        );
        assert_eq!(usage_cost_micros(&pricing, None, 100, 25, 10), None);
    });
}

/// Intent-only evidence — what a light review records: the unanchored pass
/// and the intent alone.
fn light_evidence() -> ReviewEvidence {
    ReviewEvidence {
        unanchored_pass: true,
        intent: "the diff only pins the reviewed behavior".into(),
        execution: String::new(),
        integration: String::new(),
        test_quality: String::new(),
        residual_risk: String::new(),
        independent_reviewer_id: None,
        audit_adjudication: None,
    }
}

#[test]
fn legacy_workers_decode_as_standard_risk_without_evidence() {
    crate::mnemo2::test_budget::within_budget_sync("legacy_workers_decode_as_standard_risk_without_evidence", move || {
        let worker = in_review_worker(None);
        assert_eq!(worker.review_risk, "standard");
        // A pre-evidence ledger round-trips its review without the new field.
        let value = serde_json::to_value(&worker).expect("worker JSON");
        let restored: WorkerRecord =
            serde_json::from_value(value).expect("legacy-shaped worker decodes");
        assert!(restored
            .review
            .as_ref()
            .expect("review")
            .evidence
            .is_none());
    });
}

#[test]
fn merge_gate_requires_substantive_review_evidence() {
    crate::mnemo2::test_budget::within_budget_sync("merge_gate_requires_substantive_review_evidence", move || {
        // A summary plus passing checks alone can no longer merge: the
        // legacy-shaped review (evidence absent) is rejected.
        let unevidenced = in_review_worker(None);
        let error = validate_merge(&unevidenced, "tip0001", &[], &full_lane(), &proving::MergeProof::default())
            .expect_err("a legacy review must not merge without fresh evidence");
        assert!(error.contains("structured evidence"), "{error}");

        // An anchored-only pass is not substantive either.
        let mut unanchored = evidence();
        unanchored.unanchored_pass = false;
        let rejected = validate_merge(&in_review_worker(Some(unanchored)), "tip0001", &[], &full_lane(), &proving::MergeProof::default())
            .expect_err("unanchored evidence must not merge");
        assert!(rejected.contains("unanchored"), "{rejected}");

        // Empty assessments are rejected.
        let mut empty_intent = evidence();
        empty_intent.intent = "  ".into();
        let empty = validate_merge(&in_review_worker(Some(empty_intent)), "tip0001", &[], &full_lane(), &proving::MergeProof::default())
            .expect_err("empty intent must not merge");
        assert!(empty.contains("intent"), "{empty}");

        // Complete evidence passes the gate for standard-risk work.
        validate_merge(&in_review_worker(Some(evidence())), "tip0001", &[], &full_lane(), &proving::MergeProof::default())
            .expect("complete evidence merges");
    });
}

#[test]
fn legacy_workers_decode_as_implementation_kind_without_audit_fields() {
    crate::mnemo2::test_budget::within_budget_sync("legacy_workers_decode_as_implementation_kind_without_audit_fields", move || {
        let mut worker = in_review_worker(Some(evidence()));
        worker.kind = "implementation".into();
        worker.audit_target = None;
        worker.audit_tip = None;
        // A phase-three ledger written before audits has none of the new
        // fields serialized; it must decode as a plain implementation worker.
        let legacy = json!({
            "id": "00000001000000000001",
            "name": "Worker 00000001",
            "brief": "implement the task",
            "model": "test/scripted-a",
            "model_id": "scripted-a",
            "branch": "wt/agent-00000001000000000001",
            "worktree": "",
            "status": "in_review",
            "generation": 0,
            "transcript": { "messages": [] },
            "used_tokens": 0,
            "max_tokens": 0,
            "brief_sent": true,
            "compacting": false,
            "created_at_ms": 1,
            "elapsed_ms": 1,
            "turns": 1,
            "last_activity_ms": 1,
            "checks": [],
            "findings": [],
        });
        let restored: WorkerRecord =
            serde_json::from_value(legacy).expect("pre-audit ledger decodes");
        assert_eq!(restored.kind, "implementation");
        assert!(restored.audit_target.is_none());
        assert!(restored.audit_tip.is_none());
        assert!(restored.reasoning_effort.is_none());
        // A modern audit record keeps its fields through a round-trip.
        let audit = audit_worker(WorkerStatus::Completed, "evidence0001", "tip0001");
        let audit_value = serde_json::to_value(&audit).expect("audit JSON");
        assert!(audit_value.get("kind").and_then(Value::as_str) == Some("audit"));
        let restored_audit: WorkerRecord =
            serde_json::from_value(audit_value).expect("audit worker round-trips");
        assert_eq!(restored_audit.kind, "audit");
        assert_eq!(restored_audit.audit_target.as_deref(), Some("evidence0001"));
        assert_eq!(restored_audit.audit_tip.as_deref(), Some("tip0001"));
    });
}

#[test]
fn high_risk_merge_gate_requires_a_fresh_completed_audit() {
    crate::mnemo2::test_budget::within_budget_sync("high_risk_merge_gate_requires_a_fresh_completed_audit", move || {
        let records_empty: Vec<WorkerRecord> = Vec::new();

        // High-risk work cannot merge on the lead's evidence alone.
        let mut high = in_review_worker(Some(evidence()));
        high.review_risk = "high".into();
        let missing = validate_merge(&high, "tip0001", &records_empty, &full_lane(), &proving::MergeProof::default())
            .expect_err("high-risk work needs an independent audit");
        assert!(
            missing.contains("high-risk reviews require an independent reviewer"),
            "{missing}"
        );

        // A linked adjudication without the tracked audit is refused.
        let mut untracked_evidence = evidence();
        untracked_evidence.independent_reviewer_id = Some("auditor0001".into());
        untracked_evidence.audit_adjudication = Some("accepted".into());
        let mut untracked_worker = in_review_worker(Some(untracked_evidence));
        untracked_worker.review_risk = "high".into();
        let untracked = validate_merge(&untracked_worker, "tip0001", &records_empty, &full_lane(), &proving::MergeProof::default())
            .expect_err("the linked reviewer must be a tracked worker");
        assert!(untracked.contains("not a tracked worker"), "{untracked}");

        // Linking a tracked implementation worker is refused: only
        // read-only audit workers may be linked.
        let mut implementer = cleanup_worker(
            "auditor0001",
            "wt/agent-auditor0001",
            Path::new("unused"),
            WorkerStatus::Completed,
        );
        implementer.kind = "implementation".into();
        let wrong_kind = validate_merge(&untracked_worker, "tip0001", &[implementer], &full_lane(), &proving::MergeProof::default())
            .expect_err("an implementation worker is not an independent audit");
        assert!(wrong_kind.contains("not a read-only audit worker"), "{wrong_kind}");

        // An audit still working cannot be linked.
        let mut live = audit_worker(WorkerStatus::Working, "evidence0001", "tip0001");
        live.status = WorkerStatus::Working;
        let incomplete = validate_merge(&untracked_worker, "tip0001", &[live], &full_lane(), &proving::MergeProof::default())
            .expect_err("an unfinished audit must not merge");
        assert!(incomplete.contains("not completed"), "{incomplete}");

        // An audit of another worker is refused.
        let foreign = audit_worker(WorkerStatus::Completed, "other0001", "tip0001");
        let mismatched = validate_merge(&untracked_worker, "tip0001", &[foreign], &full_lane(), &proving::MergeProof::default())
            .expect_err("a foreign audit must not link");
        assert!(mismatched.contains("reviews 'other0001'"), "{mismatched}");

        // An audit at an older tip is stale after a fix commit moved it.
        let stale = audit_worker(WorkerStatus::Completed, "evidence0001", "tip0000");
        let stale_error = validate_merge(&untracked_worker, "tip0001", &[stale], &full_lane(), &proving::MergeProof::default())
            .expect_err("a stale audit must block the merge");
        assert!(stale_error.contains("stale"), "{stale_error}");

        // Linkage without a written adjudication is refused even for
        // standard-risk work.
        let mut unadjudicated = evidence();
        unadjudicated.independent_reviewer_id = Some("auditor0001".into());
        unadjudicated.audit_adjudication = None;
        let standard = in_review_worker(Some(unadjudicated));
        let unadjudicated_error = validate_merge(
            &standard,
            "tip0001",
            &[audit_worker(WorkerStatus::Completed, "evidence0001", "tip0001")],
            &full_lane(),
            &proving::MergeProof::default(),
        )
        .expect_err("linking an audit requires an adjudication");
        assert!(
            unadjudicated_error.contains("audit_adjudication"),
            "{unadjudicated_error}"
        );

        // A completed audit at the exact merge tip plus a written
        // adjudication merges.
        let mut adjudicated = evidence();
        adjudicated.independent_reviewer_id = Some("auditor0001".into());
        adjudicated.audit_adjudication = Some("accepted".into());
        let mut reviewed = in_review_worker(Some(adjudicated));
        reviewed.review_risk = "high".into();
        validate_merge(
            &reviewed,
            "tip0001",
            &[audit_worker(WorkerStatus::Completed, "evidence0001", "tip0001")],
            &full_lane(),
            &proving::MergeProof::default(),
        )
        .expect("a fresh completed audit with an adjudication merges");
    });
}

/// A team whose worker branch carries one commit with `changes` relative to
/// the lead branch, so a review of the worker sees exactly that diff.
async fn lane_fixture(
    id: &str,
    changes: &[(&str, String)],
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    TeamRuntime,
    WorkerRecord,
    TestGit,
) {
    let git = TestGit::fake();
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&git, root.path());
    // A merge refuses main, so the fixture reviews and merges on a real
    // lead branch.
    git.create_branch(root.path(), "wt/lead");
    let record = worker(root.path(), id);
    provision_agent_worktree(
        git.as_git(),
        root.path().to_path_buf(),
        record.id.clone(),
        "wt/lead".to_string(),
    )
    .await
    .expect("provision the worker worktree");
    let files: Vec<(&str, &str)> = changes
        .iter()
        .map(|(path, contents)| (*path, contents.as_str()))
        .collect();
    git.commit_files(&record.worktree, "worker change", &files);
    let team = open_test_team(&git, root.path(), state.path(), vec![record.clone()]).await;
    (root, state, team, record, git)
}

#[tokio::test]
async fn light_change_accepts_intent_only_evidence() {
    crate::mnemo2::test_budget::within_budget("light_change_accepts_intent_only_evidence", async move {
        // A diff that only touches a *.test.ts file reviews on the unanchored
        // pass and the intent alone, and the answer says the light lane applied.
        let (_root, _state, team, record, _git) = lane_fixture(
            "lightlane0001",
            &[("src/app.test.ts", "it('works', () => {});\n".to_string())],
        )
        .await;

        let reviewed = team
            .handle_lead_host_tool(
                "team_review",
                json!({
                    "worker_id": record.id,
                    "summary": "test-only change",
                    "findings": [],
                    "evidence": {
                        "unanchored_pass": true,
                        "intent": "the diff only pins the reviewed behavior"
                    }
                }),
            )
            .await;
        assert!(reviewed.success, "{}", reviewed.output);
        assert!(
            reviewed.output.contains("light review"),
            "the answer says which lane applied: {}",
            reviewed.output
        );

        let persisted = team.worker(&record.id).await.expect("the reviewed worker");
        let review = persisted.review.as_ref().expect("the review record");
        assert_eq!(
            review.lane.as_deref(),
            Some("light review: test-only change"),
            "{persisted:?}"
        );
        // The light review persisted the intent alone: the four optional fields
        // stay empty and the record still decodes.
        let evidence = review.evidence.as_ref().expect("the evidence");
        assert_eq!(evidence.execution, "");
        assert_eq!(evidence.residual_risk, "");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn large_change_requires_full_evidence() {
    crate::mnemo2::test_budget::within_budget("large_change_requires_full_evidence", async move {
        // A 200-line source change with the same intent-only evidence is
        // refused: the error names the changed-line count and the four fields
        // the full lane still requires.
        let (_root, _state, team, record, _git) = lane_fixture(
            "lightlane0002",
            &[("src/lib.rs", "pub fn changed() {}\n".repeat(200))],
        )
        .await;

        let refused = team
            .handle_lead_host_tool(
                "team_review",
                json!({
                    "worker_id": record.id,
                    "summary": "large change",
                    "findings": [],
                    "evidence": {
                        "unanchored_pass": true,
                        "intent": "the diff only pins the reviewed behavior"
                    }
                }),
            )
            .await;
        assert!(!refused.success);
        let error = refused.output;
        assert!(error.contains("not light"), "{error}");
        assert!(error.contains("200"), "{error}");
        for field in ["execution", "integration", "test_quality", "residual_risk"] {
            assert!(error.contains(field), "{error}");
        }
        // Nothing was recorded: the worker never entered review.
        let untouched = team.worker(&record.id).await.expect("the worker");
        assert_eq!(untouched.status, WorkerStatus::Completed);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn merge_gate_accepts_a_light_review() {
    crate::mnemo2::test_budget::within_budget("merge_gate_accepts_a_light_review", async move {
        // A light review records the unanchored pass and the intent alone, and
        // the merge gate — re-deciding lightness at the same tip — lets it
        // merge without the four optional assessments.
        let (_root, _state, team, record, _git) = lane_fixture(
            "lightlane0003",
            &[("src/app.spec.ts", "it('works', () => {});\n".to_string())],
        )
        .await;

        let reviewed = team
            .review(
                &record.id,
                "test-only change".into(),
                Vec::new(),
                light_evidence(),
            )
            .await
            .expect("the light review records");
        assert_eq!(reviewed.status, WorkerStatus::InReview);
        assert_eq!(
            reviewed
                .review
                .as_ref()
                .and_then(|review| review.lane.clone()),
            Some("light review: test-only change".to_string())
        );

        team.record_check(&record.id, "cargo test".into(), "passed".into(), None)
            .await
            .expect("record the check");
        let merged = team
            .merge(&record.id)
            .await
            .expect("a light review merges");
        assert_eq!(merged.status, WorkerStatus::Merged);
        assert!(merged.merge.is_some());
        team.shutdown().await;
    })
    .await;
}

/// The lead's own bookkeeping is never a commit to make by hand: before the
/// merge commit, Mnemo commits it itself.
#[tokio::test]
#[ignore = "real-git tier"]
async fn merge_commits_dirty_bookkeeping_first() {
    crate::mnemo2::test_budget::within_budget("merge_commits_dirty_bookkeeping_first", async move {
        // Real git: the merge's commit order is what this test reads.
        let git = TestGit::Real;
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        git.init(
            root.path(),
            "main",
            &[
                ("README.md", "seed\n"),
                (".gitignore", ".worktrees/\n"),
                (".coding/plans/previous.md", "# previous plan\n"),
            ],
        );
        // A merge refuses main, so the fixture merges on a real lead branch.
        git.create_branch(root.path(), "wt/lead");
        let record = worker(root.path(), "bookkeep0001");
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            record.id.clone(),
            "wt/lead".to_string(),
        )
        .await
        .expect("provision the worker worktree");
        git.commit_files(
            &record.worktree,
            "worker change",
            &[("src/lib.rs", "pub fn worker() {}\n")],
        );
        let team = open_test_team(&git, root.path(), state.path(), vec![record.clone()]).await;
        team.review(&record.id, "test change".into(), Vec::new(), evidence())
            .await
            .expect("the review records");
        team.record_check(&record.id, "cargo test".into(), "passed".into(), None)
            .await
            .expect("record the check");
        std::fs::write(
            root.path().join(".coding").join("plans").join("previous.md"),
            "# previous plan\nledger line\n",
        )
        .expect("dirty the lead's plan");

        let merged = team
            .merge(&record.id)
            .await
            .expect("dirty bookkeeping does not block the merge");
        assert_eq!(merged.status, WorkerStatus::Merged);
        assert_eq!(
            git.as_git()
                .subject(root.path(), "HEAD~1")
                .await
                .expect("subject"),
            "coding: bookkeeping",
            "the bookkeeping commit lands directly under the merge commit"
        );
        assert_eq!(
            git.status_text(root.path()).trim(),
            "",
            "the lead is clean after the merge"
        );
        team.shutdown().await;
    })
    .await;
}

/// The lead's source edits stay the lead's: a dirty source file still refuses
/// the merge, and Mnemo commits nothing of it.
#[tokio::test]
async fn merge_refuses_a_dirty_source_file_and_commits_nothing() {
    crate::mnemo2::test_budget::within_budget("merge_refuses_a_dirty_source_file_and_commits_nothing", async move {
            let (root, _state, team, record, git) = lane_fixture(
                "dirtysrc001",
                &[("src/lib.rs", "pub fn worker() {}\n".to_string())],
            )
            .await;
            team.review(&record.id, "test change".into(), Vec::new(), evidence())
                .await
                .expect("the review records");
            team.record_check(&record.id, "cargo test".into(), "passed".into(), None)
                .await
                .expect("record the check");
            let before = git.tip(root.path());
            std::fs::write(root.path().join("README.md"), "the lead's own edit\n")
                .expect("dirty a source file");
            let refused = team
                .merge(&record.id)
                .await
                .expect_err("a dirty source file still refuses");
            assert!(
                refused.contains("the lead working tree must be clean"),
                "{refused}"
            );
            assert_eq!(git.tip(root.path()), before, "nothing was committed");
            assert!(
                git.status_text(root.path()).contains("README.md"),
                "the source file stays dirty"
            );
            team.shutdown().await;
        },
    )
    .await;
}

#[test]
fn high_risk_dispatch_requires_observable_acceptance_scenarios() {
    crate::mnemo2::test_budget::within_budget_sync("high_risk_dispatch_requires_observable_acceptance_scenarios", move || {
        let no_section =
            require_acceptance_scenarios("planid01", "# Plan\n\n## Goal\nShip it.\n")
                .expect_err("a plan without the section must block high-risk dispatch");
        assert!(no_section.contains("plan 'planid01' does not declare"), "{no_section}");
        assert!(no_section.contains("add_acceptance_scenarios"), "{no_section}");

        // A heading the board escaped into the context is prose, not the
        // plan's section.
        let escaped = require_acceptance_scenarios(
            "planid01",
            "# Plan\n\n## Context\n\\## Acceptance scenarios\n- A restart reloads every record.\n",
        )
        .expect_err("an escaped heading must not count as the section");
        assert!(escaped.contains("does not declare"), "{escaped}");

        let no_bullet = require_acceptance_scenarios(
            "planid01",
            "# Plan\n\n## Acceptance scenarios\n\n- x\n\nNone yet.\n",
        )
        .expect_err("a section without observable bullets must block high-risk dispatch");
        assert!(no_bullet.contains("no observable bullet"), "{no_bullet}");

        require_acceptance_scenarios(
            "planid01",
            "# Plan\n\n## Acceptance scenarios\n\n- A standard worker cannot merge with only a summary and passing checks.\n\n## Steps\n- done\n",
        )
        .expect("observable bullets validate high-risk dispatch");
    });
}

#[test]
fn high_risk_dispatch_accepts_complete_openspec_delta_scenarios() {
    crate::mnemo2::test_budget::within_budget_sync("high_risk_dispatch_accepts_complete_openspec_delta_scenarios", move || {
        let complete = "# Plan\n\n## Spec changes\n\n### importer\n\n#### ADDED Requirements\n\n##### Requirement: Rows survive\nThe system SHALL retain rows.\n\n###### Scenario: Contract exercised\n- **WHEN** rows are imported\n- **THEN** every row remains visible\n";
        require_acceptance_scenarios("planid01", complete)
            .expect("a complete OpenSpec scenario satisfies high-risk dispatch");
        // The acceptance is not vacuous: the same delta without its Scenario block
        // is refused, so the Requirement prose alone cannot pass (the sibling case
        // covers a Scenario that lacks THEN).
        let without_scenario = complete.replace("###### Scenario: Contract exercised\n", "");
        let refused = require_acceptance_scenarios("planid01", &without_scenario)
            .expect_err("a Requirement without a Scenario must not pass");
        assert!(refused.contains("requires acceptance scenarios"), "{refused}");
    });
}

#[test]
fn high_risk_dispatch_refuses_spec_changes_without_complete_scenarios() {
    crate::mnemo2::test_budget::within_budget_sync("high_risk_dispatch_refuses_spec_changes_without_complete_scenarios", move || {
        require_acceptance_scenarios(
            "planid01",
            "# Plan\n\n## Spec changes\n\n### importer\n\n#### REMOVED Requirements\n\n##### Requirement: Old behavior\nNo longer needed.\n",
        )
        .expect_err("a Spec changes section without scenarios must not pass");

        require_acceptance_scenarios(
            "planid01",
            "# Plan\n\n## Spec changes\n\n### importer\n\n#### MODIFIED Requirements\n\n##### Requirement: Rows survive\nThe system SHALL retain rows.\n\n###### Scenario: Incomplete\n- **WHEN** rows are imported\n",
        )
        .expect_err("a scenario without THEN must not pass");
    });
}

/// `team_status` with `detail` leaves out each worker's opening prompt and
/// brief (they repeat the plan) unless `include` names them (plan 55ffe93e
/// step 5); `data` keeps the whole record either way.
#[tokio::test]
async fn team_status_detail_omits_the_opening_prompt_unless_included() {
    crate::mnemo2::test_budget::within_budget("team_status_detail_omits_the_opening_prompt_unless_included", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let mut reviewed = reviewed_worker(root.path(), "00000001000000000001");
        let long_prompt = "the plan text repeated. ".repeat(400);
        reviewed.opening_prompt = Some(long_prompt.clone());
        reviewed.brief = "the brief repeated. ".repeat(200);
        let team = open_test_team(&git, root.path(), state.path(), vec![reviewed]).await;

        let detail = team
            .handle_lead_host_tool("team_status", json!({"detail": true}))
            .await;
        assert!(detail.success, "{}", detail.output);
        let answer: Value = serde_json::from_str(&detail.output).expect("JSON");
        let entry = &answer["result"][0];
        assert!(entry.get("opening_prompt").is_none(), "{entry}");
        assert!(entry.get("brief").is_none(), "{entry}");
        // The rest of the record is still there.
        assert_eq!(entry["review"]["evidence"]["residual_risk"], "the whole residual risk");
        // `data` keeps the whole record for internal callers.
        assert_eq!(
            detail.data.as_ref().expect("data")[0]["opening_prompt"].as_str(),
            Some(long_prompt.as_str())
        );

        let only_prompt = team
            .handle_lead_host_tool(
                "team_status",
                json!({"detail": true, "include": ["opening_prompt"]}),
            )
            .await;
        let answer: Value = serde_json::from_str(&only_prompt.output).expect("JSON");
        let entry = &answer["result"][0];
        assert_eq!(entry["opening_prompt"].as_str(), Some(long_prompt.as_str()));
        assert!(entry.get("brief").is_none(), "{entry}");

        let both = team
            .handle_lead_host_tool(
                "team_status",
                json!({"detail": true, "include": ["opening_prompt", "brief"]}),
            )
            .await;
        let answer: Value = serde_json::from_str(&both.output).expect("JSON");
        assert!(answer["result"][0]["brief"].is_string(), "{answer}");

        // Size: the default detail answer is at least the two fields smaller.
        assert!(
            detail.output.len() + 9_000 < both.output.len(),
            "detail {} vs include {}",
            detail.output.len(),
            both.output.len()
        );
        // The compact default does not change.
        let compact = team_status_answer(&team, json!({})).await;
        assert!(compact["result"][0].get("brief").is_none(), "{compact}");
        assert!(compact.to_string().len() < detail.output.len(), "{compact}");
        team.shutdown().await;
    })
    .await;
}

/// `team_status` answers compactly by default — the answer lands in the
/// lead's own context — and with the whole record on `detail`.
#[tokio::test]
async fn team_status_is_compact_by_default_and_full_on_detail() {
    crate::mnemo2::test_budget::within_budget("team_status_is_compact_by_default_and_full_on_detail", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let reviewed = reviewed_worker(root.path(), "00000001000000000001");
        let merged = merged_worker(root.path(), "00000001000000000002");
        let team = open_test_team(&git, root.path(), state.path(), vec![reviewed, merged]).await;

        let answer = team_status_answer(&team, json!({})).await;
        assert_eq!(answer["action"], "team_status");
        let entries = answer["result"].as_array().expect("a worker array");
        assert_eq!(entries.len(), 2);
        let entry = &entries[0];
        assert_eq!(entry["id"], "00000001000000000001");
        assert_eq!(entry["status"], "in_review");
        assert_eq!(entry["kind"], "implementation");
        assert_eq!(entry["tier"], "routine");
        assert_eq!(entry["model"], "scripted-a");
        assert_eq!(entry["plan_id"], "plan0001");
        assert_eq!(entry["plan_step"], 2);
        assert_eq!(entry["branch"], agent_branch("00000001000000000001"));
        assert_eq!(entry["error"], "a recorded error");
        assert_eq!(entry["cost_micros"], 1234);
        assert_eq!(entry["last_activity_ms"], 42);
        assert!(entry["pending"].is_null(), "{entry}");
        for oversized in ["brief", "opening_prompt", "inbox", "transcript"] {
            assert!(
                entry.get(oversized).is_none(),
                "the compact entry carries {oversized}: {entry}"
            );
        }
        // `name` equal to the id and `routing` are left out; `more` names the
        // parts the short entry left out (plan c269d250).
        assert!(entry.get("name").is_none(), "{entry}");
        assert!(entry.get("routing").is_none(), "{entry}");
        assert_eq!(
            answer["more"],
            json!(["findings", "checks", "review"]),
            "{answer}"
        );
        // Only the open finding, and only its identity.
        let findings = entry["findings"].as_array().expect("findings");
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0]["id"], "finding1");
        assert_eq!(findings[0]["severity"], "high");
        assert_eq!(findings[0]["title"], "the open one");
        assert_eq!(findings[0]["file"], "src/a.rs");
        assert_eq!(findings[0]["line"], 7);
        assert!(
            findings[0].get("detail").is_none(),
            "the compact finding carries its detail: {}",
            findings[0]
        );
        // Checks keep their verdict and tip prefix, not the output.
        let checks = entry["checks"].as_array().expect("checks");
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0]["name"], "cargo test");
        assert_eq!(checks[0]["status"], "passed");
        assert_eq!(checks[0]["tip"], "01234567");
        assert!(
            checks[0].get("detail").is_none(),
            "the compact check carries its output: {}",
            checks[0]
        );
        // The review keeps its summary and tip, not the evidence.
        assert_eq!(entry["review"]["summary"], "looks right");
        assert_eq!(entry["review"]["tip"], "01234567");
        assert!(
            entry["review"].get("evidence").is_none(),
            "the compact review carries its evidence: {}",
            entry["review"]
        );
        // A merged worker names its merge commit and carries no review block.
        let merged_entry = &entries[1];
        assert_eq!(merged_entry["status"], "merged");
        assert_eq!(merged_entry["merge"]["commit"], "abcdef0123456789");
        assert!(merged_entry.get("review").is_none(), "{merged_entry}");
        assert_eq!(merged_entry["kind"], "implementation");
        for key in ["tier", "branch", "worktree", "findings", "checks", "brief"] {
            assert!(
                merged_entry.get(key).is_none(),
                "the merged entry carries {key}: {merged_entry}"
            );
        }

        // `detail` returns the record as before, transcripts aside.
        let full = team_status_answer(&team, json!({"detail": true})).await;
        let entries = full["result"].as_array().expect("a worker array");
        assert_eq!(entries.len(), 2);
        let entry = &entries[0];
        // The opening prompt and the brief only on `include` (plan 55ffe93e
        // step 5; team_status_detail_omits_the_opening_prompt_unless_included).
        assert!(entry.get("brief").is_none(), "{entry}");
        assert!(entry.get("opening_prompt").is_none(), "{entry}");
        assert_eq!(entry["checks"][0]["detail"], "the whole check output");
        assert_eq!(entry["findings"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            entry["review"]["evidence"]["residual_risk"],
            "the whole residual risk"
        );
        assert!(
            entry.get("transcript").is_none(),
            "transcripts stay out: {entry}"
        );
        // `detail` carries the worker parts whole but names only `check_runs`
        // in `more` (none here: the machine ran no check).
        assert!(full.get("more").is_none(), "{full}");

        // The worker_id filter works in both forms; an unknown id still fails.
        for detail in [false, true] {
            let answer = team_status_answer(
                &team,
                json!({"worker_id": "00000001000000000002", "detail": detail}),
            )
            .await;
            let entries = answer["result"].as_array().expect("a worker array");
            assert_eq!(entries.len(), 1, "detail {detail}: {answer}");
            assert_eq!(entries[0]["id"], "00000001000000000002");
        }
        let missing = team
            .handle_lead_host_tool("team_status", json!({"worker_id": "nope"}))
            .await;
        assert!(!missing.success, "an unknown worker id fails: {}", missing.output);
        team.shutdown().await;
    })
    .await;
}

/// `more` names the parts the default `team_status` answer left out, in
/// `STATUS_PARTS` order, and is absent when the workers have none of them
/// (plan c269d250).
#[tokio::test]
async fn team_status_names_the_parts_it_left_out() {
    crate::mnemo2::test_budget::within_budget("team_status_names_the_parts_it_left_out", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let mut reviewed = reviewed_worker(root.path(), "00000001000000000001");
        reviewed.review_risk = "high".to_string();
        let team = open_test_team(&git, root.path(), state.path(), vec![reviewed]).await;
        let answer = team_status_answer(&team, json!({})).await;
        assert_eq!(
            answer["more"],
            json!(["findings", "checks", "review"]),
            "{answer}"
        );
        // `review_risk` is in the short entry only when it is high.
        assert_eq!(answer["result"][0]["review_risk"], "high", "{answer}");
        team.shutdown().await;

        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let plain = worker(root.path(), "00000001000000000002");
        let team = open_test_team(&git, root.path(), state.path(), vec![plain]).await;
        let answer = team_status_answer(&team, json!({})).await;
        assert!(answer.get("more").is_none(), "{answer}");
        assert!(
            answer["result"][0].get("review_risk").is_none(),
            "{answer}"
        );
        team.shutdown().await;
    })
    .await;
}

/// Every worker part named in `include` comes back exactly as `detail`
/// returns it, for an open and a merged worker, and `more` no longer names
/// it (plan c269d250).
#[tokio::test]
async fn team_status_include_returns_each_part_like_detail() {
    crate::mnemo2::test_budget::within_budget("team_status_include_returns_each_part_like_detail", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let open = reviewed_worker(root.path(), "00000001000000000001");
        let mut merged = merged_worker(root.path(), "00000001000000000002");
        merged.opening_prompt = Some("the merged opening prompt".to_string());
        merged.brief = "the merged brief".to_string();
        merged.findings = open.findings.clone();
        merged.checks = open.checks.clone();
        merged.review = open.review.clone();
        let team = open_test_team(&git, root.path(), state.path(), vec![open, merged]).await;
        for part in crate::mnemo2::team::lead_tools::STATUS_PARTS {
            if part == "check_runs" {
                continue;
            }
            let included = team_status_answer(&team, json!({"include": [part]})).await;
            let detail =
                team_status_answer(&team, json!({"detail": true, "include": [part]})).await;
            let included_entries = included["result"].as_array().expect("workers");
            let detail_entries = detail["result"].as_array().expect("workers");
            assert_eq!(included_entries.len(), 2, "{included}");
            for (index, (with, full)) in
                included_entries.iter().zip(detail_entries.iter()).enumerate()
            {
                assert_eq!(
                    with.get(part),
                    full.get(part),
                    "worker {index}, part {part}: include {with} vs detail {full}"
                );
            }
            if let Some(more) = included.get("more").and_then(Value::as_array) {
                assert!(
                    !more.iter().any(|name| name == part),
                    "more still names {part}: {included}"
                );
            }
        }
        team.shutdown().await;
    })
    .await;
}

/// A merged worker's short entry holds only its identity, plan step, merge
/// commit and any error, and is under 400 characters (plan c269d250).
#[tokio::test]
async fn a_merged_worker_is_one_short_entry() {
    crate::mnemo2::test_budget::within_budget("a_merged_worker_is_one_short_entry", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let reviewed = reviewed_worker(root.path(), "00000001000000000001");
        let mut with_error = merged_worker(root.path(), "00000001000000000001");
        with_error.error =
            Some("merged, but its worktree cleanup did not finish: removed".to_string());
        with_error.model = Some("scripted-a".to_string());
        with_error.plan_id = Some("plan0001".to_string());
        with_error.plan_step = Some(2);
        with_error.findings = reviewed.findings;
        with_error.checks = reviewed.checks;
        with_error.review = reviewed.review;
        with_error.brief = "the whole brief ".repeat(40);
        with_error.opening_prompt = Some("the whole opening prompt ".repeat(40));
        let plain = merged_worker(root.path(), "00000001000000000002");
        let team =
            open_test_team(&git, root.path(), state.path(), vec![with_error, plain]).await;
        let answer = team_status_answer(&team, json!({})).await;
        let entries = answer["result"].as_array().expect("workers");
        let entry = &entries[0];
        let allowed = [
            "error", "id", "kind", "merge", "model", "plan_id", "plan_step", "status",
        ];
        for key in entry.as_object().expect("object").keys() {
            assert!(
                allowed.contains(&key.as_str()),
                "unexpected key {key}: {entry}"
            );
        }
        assert_eq!(
            entry["error"],
            "merged, but its worktree cleanup did not finish: removed"
        );
        assert_eq!(entry["merge"]["commit"], "abcdef0123456789");
        assert!(
            entry.to_string().len() < 400,
            "the merged entry is {} chars: {entry}",
            entry.to_string().len()
        );
        assert!(entries[1].get("error").is_none(), "{}", entries[1]);
        team.shutdown().await;
    })
    .await;
}

/// `team_status` for one worker stays short even when five recent runs of
/// other workers each carry fifty flaky test names, and names none of them
/// (plan c269d250).
#[tokio::test]
async fn team_status_for_one_worker_stays_short_with_a_busy_check_history() {
    crate::mnemo2::test_budget::within_budget("team_status_for_one_worker_stays_short_with_a_busy_check_history", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let reviewed = reviewed_worker(root.path(), "00000001000000000001");
        let team = open_test_team(&git, root.path(), state.path(), vec![reviewed]).await;
        let flaky: Vec<String> = (0..50)
            .map(|index| format!("flaky_test_name_{index}"))
            .collect();
        for index in 0..5 {
            crate::mnemo2::team::check_run::activity::push_flaky_run(
                &team.check_runs.activity,
                &format!("other{index:03}"),
                &format!("tip{index:04}"),
                &flaky,
            );
        }
        let answer =
            team_status_answer(&team, json!({"worker_id": "00000001000000000001"})).await;
        let text = answer.to_string();
        assert!(
            text.len() < 1_500,
            "the answer is {} characters: {text}",
            text.len()
        );
        for index in 0..5 {
            assert!(!text.contains(&format!("other{index:03}")), "{text}");
        }
        for name in &flaky {
            assert!(
                !text.contains(name.as_str()),
                "flaky test name leaked: {name}"
            );
        }
        let full = team_status_answer(
            &team,
            json!({"worker_id": "00000001000000000001", "include": ["check_runs"]}),
        )
        .await;
        assert_eq!(
            full["check_activity"]["recent"].as_array().map(Vec::len),
            Some(5),
            "{full}"
        );
        // `detail` carries the whole record; only the full check runs are left
        // out and named in `more`.
        let detail = team_status_answer(
            &team,
            json!({"worker_id": "00000001000000000001", "detail": true}),
        )
        .await;
        assert_eq!(detail["more"], json!(["check_runs"]), "{detail}");
        team.shutdown().await;
    })
    .await;
}

/// A team_review answer shows at most 160 characters of a long review
/// summary, and `data` keeps the whole summary (plan c269d250).
#[tokio::test]
async fn a_review_answer_does_not_repeat_the_whole_summary() {
    crate::mnemo2::test_budget::within_budget("a_review_answer_does_not_repeat_the_whole_summary", async move {
        use crate::mnemo2::dispatch_routing::RoutingMode;
        let fixture = review_fixture(RoutingMode::Off, "summary000001").await;
        let summary = "s".repeat(2_000);
        let args = json!({
            "worker_id": fixture.record.id,
            "summary": summary,
            "findings": [],
            "evidence": serde_json::to_value(evidence()).expect("evidence"),
        });
        let answer = fixture.team.handle_lead_host_tool("team_review", args).await;
        assert!(answer.success, "{answer:?}");
        let parsed: Value = serde_json::from_str(&answer.output).expect("JSON answer");
        let short = parsed["result"]["review"]["summary"]
            .as_str()
            .expect("the review summary");
        assert!(
            short.chars().count() <= 161,
            "{} chars: {short}",
            short.chars().count()
        );
        assert!(short.ends_with('…'), "{short}");
        let data_summary = answer
            .data
            .as_ref()
            .expect("data")
            .get("review")
            .and_then(|review| review.get("summary"))
            .and_then(Value::as_str)
            .expect("the whole summary in data");
        assert_eq!(data_summary.len(), 2_000);
        fixture.team.shutdown().await;
    })
    .await;
}

/// `short_entry` trims the agent, caps `stale_overlap` at five names and cuts
/// the review summary to 160 characters on character boundaries; `include`
/// puts the full parts back (plan c269d250).
#[test]
fn the_short_entry_cuts_the_agent_and_the_overlap() {
    crate::mnemo2::test_budget::within_budget_sync("the_short_entry_cuts_the_agent_and_the_overlap", move || {
        let names: Vec<String> = (0..7).map(|index| format!("src/file_{index}.rs")).collect();
        let summary = "é".repeat(200);
        let full_agent = json!({
            "id": "a1b2c3",
            "transcript": "transcript.jsonl",
            "last_activity_ms": 1700000000000_u128,
            "tool_calls": 7,
            "tokens": 1200,
            "input_tokens": 900,
            "output_tokens": 300,
            "cache_read_tokens": 10,
            "cache_write_tokens": 20,
            "started_ms": 1699999999000_u128,
            "cost_micros": 4200,
            "cost_note": "estimate",
            "finished": false,
            "stalled": false,
            "waiting_on_background": false,
        });
        let full = json!({
            "id": "worker01",
            "status": "in_review",
            "agent": full_agent,
            "stale_overlap": names,
            "routing": {"hint_tier": "routine", "routed_by": "laya"},
            "review": {"summary": summary, "tip": "abcdef01", "lane": "review"},
            "findings": [],
            "checks": [],
        });
        let mut compact = full.clone();
        compact["name"] = json!("worker01");

        let short = crate::mnemo2::team::lead_tools::short_entry(&compact, &full, &[]);
        assert!(short.get("routing").is_none(), "{short}");
        assert_eq!(short["stale_overlap"], json!(names[..5]), "{short}");
        assert_eq!(short["stale_overlap_more"], 2, "{short}");
        let mut agent_keys: Vec<String> = short["agent"]
            .as_object()
            .expect("the agent object")
            .keys()
            .cloned()
            .collect();
        agent_keys.sort();
        assert_eq!(
            agent_keys,
            [
                "finished",
                "id",
                "last_activity_ms",
                "stalled",
                "tokens",
                "tool_calls",
                "transcript"
            ],
            "{short}"
        );
        assert_eq!(
            short["review"]["summary"],
            json!(format!("{}…", "é".repeat(160))),
            "{short}"
        );

        let mut waiting = full.clone();
        waiting["agent"]["waiting_on_background"] = json!(true);
        let mut waiting_compact = waiting.clone();
        waiting_compact["name"] = json!("worker01");
        let short_waiting =
            crate::mnemo2::team::lead_tools::short_entry(&waiting_compact, &waiting, &[]);
        assert_eq!(
            short_waiting["agent"]["waiting_on_background"], true,
            "{short_waiting}"
        );

        let include = vec![
            "agent".to_string(),
            "stale_overlap".to_string(),
            "routing".to_string(),
        ];
        let included = crate::mnemo2::team::lead_tools::short_entry(&compact, &full, &include);
        assert_eq!(included["agent"], full["agent"], "{included}");
        assert_eq!(
            included["stale_overlap"], full["stale_overlap"],
            "{included}"
        );
        assert_eq!(included["routing"], full["routing"], "{included}");
        assert!(included.get("stale_overlap_more").is_none(), "{included}");
    });
}

/// A `team_status` answer for one plan shows only its workers' check runs,
/// not another plan's (plan c269d250).
#[tokio::test]
async fn team_status_for_a_plan_shows_its_workers_runs() {
    crate::mnemo2::test_budget::within_budget("team_status_for_a_plan_shows_its_workers_runs", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let first_id = "00000001000000000001";
        let second_id = "00000001000000000002";
        let mut first = worker(root.path(), first_id);
        first.plan_id = Some("planone".to_string());
        first.plan_step = Some(1);
        let mut second = worker(root.path(), second_id);
        second.plan_id = Some("plantwo".to_string());
        second.plan_step = Some(1);
        let team = open_test_team(&git, root.path(), state.path(), vec![first, second]).await;
        let flaky = vec!["flaky_test_name".to_string()];
        crate::mnemo2::team::check_run::activity::push_flaky_run(
            &team.check_runs.activity,
            first_id,
            "tip00001",
            &flaky,
        );
        crate::mnemo2::team::check_run::activity::push_flaky_run(
            &team.check_runs.activity,
            second_id,
            "tip00002",
            &flaky,
        );
        let answer = team_status_answer(&team, json!({"plan_id": "planone"})).await;
        let recent = answer["check_activity"]["recent"]
            .as_array()
            .expect("recent runs");
        assert_eq!(recent.len(), 1, "{answer}");
        assert_eq!(recent[0]["worker_ids"], json!([first_id]), "{answer}");
        let text = answer.to_string();
        assert!(!text.contains(second_id), "{text}");
        team.shutdown().await;
    })
    .await;
}

/// A plain status view (no `detail`) leaves the worker's conversation out;
/// `detail` keeps it and the record parts are equal (plan c269d250).
#[test]
fn a_plain_status_view_leaves_the_conversation_out() {
    crate::mnemo2::test_budget::within_budget_sync("a_plain_status_view_leaves_the_conversation_out", move || {
        let dir = tempfile::tempdir().expect("dir");
        let mut record = worker(dir.path(), "plainview01");
        let marker = "unique-conversation-marker";
        record.transcript = std::sync::Arc::new(mnemo::headless::Transcript {
            messages: vec![mnemo::provider::Message::text(
                mnemo::provider::Role::User,
                marker,
            )],
        });
        let plain = crate::mnemo2::team::lead_tools::status_record_view(&record, false);
        let full = crate::mnemo2::team::lead_tools::status_record_view(&record, true);
        assert!(!plain.to_string().contains(marker), "{plain}");
        assert!(full.to_string().contains(marker), "{full}");
        for part in ["findings", "checks", "review"] {
            assert_eq!(plain.get(part), full.get(part), "part {part}");
        }
    });
}

/// Every team tool answers with the same compact worker entry the lead
/// already reads from `team_status`; the whole record stays in `data`.
#[tokio::test]
async fn team_tools_answer_with_the_compact_worker_entry() {
    crate::mnemo2::test_budget::within_budget("team_tools_answer_with_the_compact_worker_entry", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        // A cleaned-up worker keeps its branch, so a check resolves the tip
        // without a live checkout.
        let id = "00000001000000000001";
        let mut worker = reviewed_worker(root.path(), id);
        worker.status = WorkerStatus::Cancelled;
        worker.worktree = std::path::PathBuf::new();
        worker.checks.clear();
        git.branch(root.path(), &agent_branch(id), None);
        let team = open_test_team(&git, root.path(), state.path(), vec![worker]).await;

        let answer = team
            .handle_lead_host_tool(
                "team_check",
                json!({
                    "worker_id": id,
                    "name": "cargo test --workspace",
                    "status": "passed",
                    "detail": "the whole check output again",
                }),
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let receipt: Value = serde_json::from_str(&answer.output).expect("JSON receipt");
        assert_eq!(receipt["action"], "team_check");
        let entry = &receipt["result"];
        assert_eq!(entry["id"], id);
        assert_eq!(entry["status"], "cancelled");
        // Status, checks and findings stay; the oversized fields do not.
        let checks = entry["checks"].as_array().expect("checks");
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0]["name"], "cargo test --workspace");
        assert_eq!(checks[0]["status"], "passed");
        assert_eq!(checks[0]["tip"].as_str().map(str::len), Some(8), "{entry}");
        assert!(
            checks[0].get("detail").is_none(),
            "the compact check carries its output: {}",
            checks[0]
        );
        let findings = entry["findings"].as_array().expect("findings");
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0]["id"], "finding1");
        for oversized in ["brief", "opening_prompt", "inbox", "transcript"] {
            assert!(
                entry.get(oversized).is_none(),
                "the team tool answer carries {oversized}: {entry}"
            );
        }
        // The whole record stays in `data` for callers that need it.
        let data = answer.data.as_ref().expect("structured data");
        assert_eq!(data["brief"], "the whole brief");
        assert_eq!(data["opening_prompt"], "the whole opening prompt");

        team.shutdown().await;
    })
    .await;
}

/// A release forgets every helper that led, so a helper that closes after
/// one cannot keep a stale claim alive, and a detached lead remembers no
/// new helper until it attaches again.
#[tokio::test]
async fn a_release_forgets_every_external_bridge() {
    crate::mnemo2::test_budget::within_budget("a_release_forgets_every_external_bridge", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;

        // Two helpers led; one closing must leave the other in charge.
        assert!(team.attach_external_lead(), "the first attach takes the team");
        team.note_external_bridge("a");
        team.note_external_bridge("b");
        assert_eq!(team.forget_external_bridge("a"), 1, "b still leads");

        // A release forgets every helper, and none is noted while detached.
        assert!(team.detach_external_lead());
        team.note_external_bridge("c");
        assert_eq!(team.forget_external_bridge("b"), 0, "the release forgot b");
        assert_eq!(team.forget_external_bridge("c"), 0, "a detached lead notes no helper");

        // The next attach starts with no remembered helpers.
        assert!(team.attach_external_lead(), "it can lead again");
        assert_eq!(team.forget_external_bridge("a"), 0, "the release had cleared the set");
        team.shutdown().await;
    })
    .await;
}

/// `team_status` says who leads: the in-app lead, an attached Claude Code
/// session, or one that was released for silence.
#[tokio::test]
async fn team_status_names_the_lead_and_whether_it_is_attached() {
    crate::mnemo2::test_budget::within_budget("team_status_names_the_lead_and_whether_it_is_attached", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;

        // No external lead: Mnemo2's own lead leads.
        let answer = team_status_answer(&team, json!({})).await;
        assert_eq!(
            answer["lead"],
            json!({"kind": "in_app", "attached": false, "since_ms": null, "idle_since_ms": null}),
            "{answer}"
        );

        // An attached Claude Code session leads.
        assert!(team.attach_external_lead(), "the first attach takes the team");
        let answer = team_status_answer(&team, json!({})).await;
        assert_eq!(answer["lead"]["kind"], "external", "{answer}");
        assert_eq!(answer["lead"]["attached"], true, "{answer}");
        assert!(answer["lead"]["since_ms"].as_u64().is_some(), "{answer}");
        assert!(answer["lead"]["idle_since_ms"].is_null(), "{answer}");

        // Released for silence: still the external session, no longer attached.
        assert!(team.detach_external_lead());
        team.mark_external_lead_idle(4242);
        let answer = team_status_answer(&team, json!({})).await;
        assert_eq!(answer["lead"]["kind"], "external", "{answer}");
        assert_eq!(answer["lead"]["attached"], false, "{answer}");
        assert!(answer["lead"]["since_ms"].is_null(), "{answer}");
        assert_eq!(answer["lead"]["idle_since_ms"], 4242, "{answer}");
        team.shutdown().await;
    })
    .await;
}

/// The Plans tab reads a plan's markdown through the team. An id no board
/// row names is refused before any plan file is touched, so a stray file
/// in `.coding/plans/` can never leak out through the command.
#[tokio::test]
async fn plan_document_returns_the_markdown_and_refuses_unknown_ids() {
    crate::mnemo2::test_budget::within_budget("plan_document_returns_the_markdown_and_refuses_unknown_ids", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let plans_dir = root.path().join(".coding/plans");
        std::fs::create_dir_all(&plans_dir).expect("plans dir");
        let board = PlanBoard::new(&plans_dir, root.path().join(".coding/reviews"));
        let plan = board
            .create(mnemo::app::plan_board::PlanDraft {
                title: "Plans tab".into(),
                goal: "Show the whole plan".into(),
                context: "verified: the card hides the context; src-tauri/src/mnemo2/ipc.rs and mnemo2/src/components/PlanTab.svelte carry the fix; verify with cargo test.".into(),
                steps: vec!["**Expose** the document in src-tauri/src/mnemo2/ipc.rs".into()],

                acceptance: vec!["Details shows the context".into()],
                ..Default::default()
            })
            .expect("create the plan");
        let stray = "deadbeef";
        std::fs::write(
            plans_dir.join(format!("{stray}.md")),
            "# Plan: stray\n\n## Context\n\nunreachable\n",
        )
        .expect("stray plan file");
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        let team = Arc::new(team);
        team.attach_board(Arc::new(board));

        let document = team.plan_document(&plan.id).expect("the plan document");
        assert!(document.contains("## Context"), "{document}");
        assert!(document.contains("verified: the card hides the context"), "{document}");

        let refused = team
            .plan_document(stray)
            .expect_err("an id no board row names is refused");
        assert!(refused.contains(stray), "{refused}");
        team.shutdown().await;
    })
    .await;
}

/// The lead's `team_dispatch` schema offers a read-back first turn for
/// large or subtle specs, as a boolean opt-in.
#[tokio::test]
async fn team_dispatch_schema_offers_read_back() {
    crate::mnemo2::test_budget::within_budget("team_dispatch_schema_offers_read_back", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;

        let dispatch = team
            .lead_host_tools()
            .into_iter()
            .find(|tool| tool.name == "team_dispatch")
            .expect("team_dispatch");
        let read_back = &dispatch.parameters["properties"]["read_back"];
        assert_eq!(read_back["type"], json!("boolean"), "{read_back}");
        let description = read_back["description"]
            .as_str()
            .expect("a read_back description");
        assert!(description.contains("No questions."), "{description}");
        assert!(description.contains("waits for the lead's reply"), "{description}");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn team_dispatch_refuses_unmet_openspec_apply_requirements() {
    crate::mnemo2::test_budget::within_budget("team_dispatch_refuses_unmet_openspec_apply_requirements", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        let openspec = root.path().join(".coding/openspec");
        let templates = openspec.join("schemas/custom/templates");
        std::fs::create_dir_all(&templates).expect("schema templates");
        for id in ["proposal", "research", "tasks"] {
            std::fs::write(templates.join(format!("{id}.md")), format!("# {id}\n"))
                .expect("template");
        }
        std::fs::write(
            openspec.join("schemas/custom/schema.yaml"),
            "name: custom\nversion: 1\nartifacts:\n  - {id: proposal, generates: proposal.md, template: proposal.md}\n  - {id: research, generates: research.md, template: research.md, instruction: Record evidence.}\n  - {id: tasks, generates: tasks.md, template: tasks.md}\napply: {requires: [research], tracks: tasks.md}\n",
        )
        .expect("schema.yaml");
        std::fs::write(
            openspec.join("config.yaml"),
            "schema: custom\nrules:\n  research: Cite the source.\n",
        )
        .expect("config.yaml");
        let board = PlanBoard::new(
            root.path().join(".coding/plans"),
            root.path().join(".coding/reviews"),
        );
        let plan = board
            .create(mnemo::app::plan_board::PlanDraft {
                title: "Needs research".to_string(),
                goal: "Implement safely".to_string(),
                context: "Symptom: dispatch lacks artifact gates; src-tauri/src/mnemo2/team.rs validates the plan; verify with cargo test.".to_string(),
                steps: vec!["Implement in src-tauri/src/mnemo2/team.rs and run cargo test".to_string()],
                ..Default::default()
            })
            .expect("creation is allowed before apply requirements are met");
        let team = Arc::new(team);
        team.attach_board(Arc::new(board));

        let error = team
            .dispatch_request(DispatchRequest {
                brief: "Implement the plan".to_string(),
                tier: None,
                dispatch_routing: false,
                source: DispatchSource::Ipc,
                sender: MessageSender::User,
                model: None,
                reasoning_effort: None,
                worker_id: None,
                plan: Some(PlanRef {
                    plan_id: plan.id.clone(),
                    step: 0,
                }),
                review_risk: None,
                read_back: false,
            })
            .await
            .expect_err("apply.requires must refuse dispatch");
        assert!(error.contains("cannot be dispatched"), "{error}");
        assert!(error.contains("artifact 'research'"), "{error}");
        assert!(error.contains("Cite the source."), "{error}");
        assert!(team.records.lock().await.is_empty());
        team.shutdown().await;
    })
    .await;
}

/// Idempotent re-dispatch compares `read_back` like the brief: the same
/// worker id with a different value is refused rather than silently
/// re-pinned.
#[tokio::test]
async fn redispatch_with_a_different_read_back_is_refused() {
    crate::mnemo2::test_budget::within_budget("redispatch_with_a_different_read_back_is_refused", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let mut existing = worker(root.path(), "00000001000000000001");
        existing.brief = "BRIEF-91x".to_string();
        let team = open_test_team(&git, root.path(), state.path(), vec![existing.clone()]).await;

        let (reused, fresh) = team
            .dispatch_request(DispatchRequest {
                brief: "BRIEF-91x".to_string(),
                tier: None,
                dispatch_routing: false,
            source: DispatchSource::Ipc,
                sender: MessageSender::User,
                model: None,
                reasoning_effort: None,
                worker_id: Some(existing.id.clone()),
                plan: None,
                review_risk: None,
                read_back: false,
            })
            .await
            .expect("the identical re-dispatch reuses the worker");
        assert!(fresh, "the identical re-dispatch is a reuse");
        assert_eq!(reused.id, existing.id);

        let refused = team
            .dispatch_request(DispatchRequest {
                brief: "BRIEF-91x".to_string(),
                tier: None,
                dispatch_routing: false,
            source: DispatchSource::Ipc,
                sender: MessageSender::User,
                model: None,
                reasoning_effort: None,
                worker_id: Some(existing.id.clone()),
                plan: None,
                review_risk: None,
                read_back: true,
            })
            .await
            .expect_err("a different read_back is refused");
        assert!(refused.contains("read_back"), "{refused}");
        team.shutdown().await;
    })
    .await;
}

/// Every newly recorded finding lands in the workspace findings ledger, and
/// re-recording the same review appends nothing (plan 3c2ec71c step 1).
#[tokio::test]
async fn review_appends_findings_ledger_rows() {
    crate::mnemo2::test_budget::within_budget("review_appends_findings_ledger_rows", async move {
        use crate::mnemo2::dispatch_routing::RoutingMode;
        let fixture = review_fixture(RoutingMode::Off, "ledger000001").await;
        let mut finding = open_finding("finding1");
        finding.category = Some("vacuous-test".to_string());
        finding.enforce = Some("test".to_string());
        fixture
            .team
            .review(
                &fixture.record.id,
                "first pass".into(),
                vec![finding.clone()],
                evidence(),
            )
            .await
            .expect("record the review");
        let path = fixture._root.path().join(".coding/reviews/findings.jsonl");
        let rows = std::fs::read_to_string(&path).expect("findings ledger");
        let rows: Vec<serde_json::Value> = rows
            .lines()
            .map(|line| serde_json::from_str(line).expect("ledger row"))
            .collect();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["worker_id"], fixture.record.id.as_str());
        assert_eq!(rows[0]["finding_id"], "finding1");
        assert_eq!(rows[0]["category"], "vacuous-test");
        assert_eq!(rows[0]["enforce"], "test");
        assert_eq!(rows[0]["tier"], "high");
        fixture
            .team
            .review(
                &fixture.record.id,
                "second pass".into(),
                vec![finding],
                evidence(),
            )
            .await
            .expect("re-record the same finding");
        let rows = std::fs::read_to_string(&path).expect("findings ledger");
        assert_eq!(rows.lines().count(), 1, "the same review appends nothing");
        fixture.team.shutdown().await;
    })
    .await;
}

/// A review's answer tells the lead which finding categories are in use, so
/// it can reuse one instead of inventing a slug (plan 3c2ec71c step 1).
#[tokio::test]
async fn team_review_answer_lists_finding_categories() {
    crate::mnemo2::test_budget::within_budget("team_review_answer_lists_finding_categories", async move {
        use crate::mnemo2::dispatch_routing::RoutingMode;
        let fixture = review_fixture(RoutingMode::Off, "category000001").await;
        let args = json!({
            "worker_id": fixture.record.id,
            "summary": "checked the diff",
            "findings": [{
                "title": "vacuous assert",
                "detail": "asserts true",
                "file": "src/lib.rs",
                "severity": "low",
                "category": "vacuous-test",
                "enforce": "test"
            }],
            "evidence": serde_json::to_value(evidence()).expect("evidence"),
        });
        let answer = fixture.team.handle_lead_host_tool("team_review", args).await;
        assert!(answer.success, "{answer:?}");
        assert!(
            answer
                .output
                .contains("Finding categories in use: vacuous-test (1)"),
            "{}",
            answer.output
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// A review answer says when a category has now come up in its third worker's
/// review, and that review adds exactly one backlog proposal for a guard
/// (plan 3c2ec71c step 2).
#[tokio::test]
async fn third_worker_with_category_proposes_a_guard() {
    crate::mnemo2::test_budget::within_budget("third_worker_with_category_proposes_a_guard", async move {
        let git = TestGit::fake();
        use crate::mnemo2::dispatch_routing::{save_routing_settings, RoutingMode, RoutingSettings};
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        let config = tempfile::tempdir().expect("config");
        init_git(&git, root.path());
        save_routing_settings(
            config.path(),
            &RoutingSettings {
                mode: RoutingMode::Off,
                ..RoutingSettings::default()
            },
        )
        .expect("routing settings");
        let mut records = Vec::new();
        // Distinct in their first 8 chars: that prefix names the branch/worktree.
        for id in ["thrdwkr1", "thrdwkr2", "thrdwkr3", "thrdwkr4"] {
            let record = worker(root.path(), id);
            provision_agent_worktree(
                git.as_git(),
                root.path().to_path_buf(),
                record.id.clone(),
                "main".to_string(),
            )
            .await
            .expect("worker checkout");
            records.push(record);
        }
        let team = open_test_team_with_config(
            &git,
            root.path(),
            state.path(),
            records.clone(),
            config.path(),
        )
        .await;
        let review = |record: &WorkerRecord| {
            json!({
                "worker_id": record.id,
                "summary": "checked the diff",
                "findings": [{
                    "title": "vacuous assert",
                    "detail": "asserts true",
                    "file": "src/lib.rs",
                    "severity": "low",
                    "category": "vacuous-test",
                    "enforce": "test"
                }],
                "evidence": serde_json::to_value(evidence()).expect("evidence"),
            })
        };
        let backlog = root.path().join(".coding").join("backlog.jsonl");
        let marker = "[finding-category:vacuous-test]";
        for record in &records[..2] {
            let answer = team.handle_lead_host_tool("team_review", review(record)).await;
            assert!(answer.success, "{answer:?}");
            assert!(
                !answer.output.contains("Finding category 'vacuous-test'"),
                "two workers are not a pattern yet: {}",
                answer.output
            );
        }
        assert!(!backlog.exists(), "two workers propose nothing");
        let answer = team.handle_lead_host_tool("team_review", review(&records[2])).await;
        assert!(answer.success, "{answer:?}");
        assert!(
            answer.output.contains(
                "Finding category 'vacuous-test' has now come up in 3 reviews; \
             a backlog item proposes enforcing it."
            ),
            "{}",
            answer.output
        );
        let proposals: Vec<String> = std::fs::read_to_string(&backlog)
            .expect("backlog file")
            .lines()
            .filter(|line| line.contains(marker))
            .map(str::to_string)
            .collect();
        assert_eq!(proposals.len(), 1, "{proposals:?}");
        let answer = team.handle_lead_host_tool("team_review", review(&records[3])).await;
        assert!(answer.success, "{answer:?}");
        assert!(
            answer.output.contains(
                "Finding category 'vacuous-test' has now come up in 4 reviews; \
             a backlog item proposes enforcing it."
            ),
            "{}",
            answer.output
        );
        let after = std::fs::read_to_string(&backlog).expect("backlog file");
        assert_eq!(
            after.lines().filter(|line| line.contains(marker)).count(),
            1,
            "a fourth worker adds no second proposal"
        );
        team.shutdown().await;
    })
    .await;
}
#[tokio::test]
async fn review_and_fix_rounds_are_counted() {
    crate::mnemo2::test_budget::within_budget("review_and_fix_rounds_are_counted", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let record = worker(root.path(), "rounds000001");
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            record.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the worker checkout");
        let team = open_test_team(&git, root.path(), state.path(), vec![record.clone()]).await;

        let first = team
            .review(
                &record.id,
                "first pass".into(),
                vec![open_finding("finding1")],
                evidence(),
            )
            .await
            .expect("record the first review");
        assert_eq!(first.review_rounds, 1, "{first:?}");
        assert_eq!(first.fix_rounds, 0, "{first:?}");

        let routed = team
            .route_fix(&record.id, "finding1")
            .await
            .expect("route the finding back to the worker");
        assert_eq!(routed.review_rounds, 1, "{routed:?}");
        assert_eq!(routed.fix_rounds, 1, "{routed:?}");

        // The test endpoint cannot serve the fixer turn; freeze the session and
        // review the still-open finding again: that is review round two.
        team.stop_inner(&record.id).await.expect("stop the worker");
        let second = team
            .review(
                &record.id,
                "second pass".into(),
                vec![open_finding("finding1")],
                evidence(),
            )
            .await
            .expect("record the second review");
        assert_eq!(second.review_rounds, 2, "{second:?}");
        assert_eq!(second.fix_rounds, 1, "{second:?}");
        team.shutdown().await;
    })
    .await;
}

/// An independent audit is counted on the worker it audits, never on the
/// audit worker itself (plan 40eef714 step 4).
#[tokio::test]
async fn audit_dispatch_counts_on_the_target() {
    crate::mnemo2::test_budget::within_budget("audit_dispatch_counts_on_the_target", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let plans_dir = root.path().join(".coding/plans");
        std::fs::create_dir_all(&plans_dir).expect("plans dir");
        let board = PlanBoard::new(&plans_dir, root.path().join(".coding/reviews"));
        let plan = board
            .create(mnemo::app::plan_board::PlanDraft {
                title: "Audited plan".into(),
                goal: "Count the audits".into(),
                context: "verified: src-tauri/src/mnemo2/team.rs records the audit round.".into(),
                steps: vec!["**Count** the audits in src-tauri/src/mnemo2/team.rs".into()],
                acceptance: vec!["The audited worker records the audit".into()],
                ..Default::default()
            })
            .expect("create the plan");
        let mut record = worker(root.path(), "audited00001");
        record.plan_id = Some(plan.id.clone());
        record.plan_step = Some(0);
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            record.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the worker checkout");
        let team = open_test_team(&git, root.path(), state.path(), vec![record.clone()]).await;
        let team = Arc::new(team);
        team.attach_board(Arc::new(board));

        let (audit, reused) = team
            .audit_dispatch(&record.id, "auditworker1", None, None, None)
            .await
            .expect("dispatch the audit");
        assert!(!reused, "a fresh audit is not a reuse");
        assert_eq!(audit.kind, "audit", "{audit:?}");
        assert_eq!(audit.audits, 0, "the count lands on the target: {audit:?}");
        let target = team.worker(&record.id).await.expect("the audited worker");
        assert_eq!(target.audits, 1, "{target:?}");
        team.shutdown().await;
    })
    .await;
}

/// An audit that reported ends its own session (plan 5779641): the
/// slot it held is freed the moment its turn ends, without the lead
/// stopping it, and its report is already recorded when that happens.
#[tokio::test]
async fn finished_audit_releases_its_slot() {
    crate::mnemo2::test_budget::within_budget("finished_audit_releases_its_slot", async move {
        let (fixture, _notices) = nudge_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings::default(),
            None,
            vec![
                // The audit reports through message_parent, then ends its
                // turn — exactly what audit_prompt() tells it to do.
                tool_call_batch(
                    "audit-report",
                    "message_parent",
                    r#"{"text":"Read-only audit: no findings; the change matches its plan."}"#,
                ),
                vec![
                    mnemo::provider::LlmEvent::TextDelta {
                        text: "reported".to_string(),
                    },
                    mnemo::provider::LlmEvent::Finish {
                        reason: mnemo::provider::FinishReason::Stop,
                    },
                ],
            ],
        )
        .await;
        let team = &fixture.team;
        // One slot: the audit itself is the only worker that may hold it.
        team.persistence.slots.store(1, Ordering::SeqCst);
        // The audited implementation worker: an idle record with a live
        // checkout, dispatched on the fixture's board plan.
        let mut target = worker(fixture._root.path(), "target00001");
        target.plan_id = Some(fixture.plan_id.clone());
        target.plan_step = Some(0);
        provision_agent_worktree(
            fixture.git.as_git(),
            fixture._root.path().to_path_buf(),
            target.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the target checkout");
        team.records.lock().await.push(target.clone());

        let (audit, reused) = team
            .audit_dispatch(&target.id, "auditworker1", None, None, None)
            .await
            .expect("dispatch the audit into the one slot");
        assert!(!reused, "a fresh audit is not a reuse");
        let audit_id = audit.id.clone();
        let finished = eventually(|| async {
            let record = team.worker(&audit_id).await.ok()?;
            (record.status == WorkerStatus::Completed).then_some(record)
        })
        .await;
        // The report was recorded before the session ended.
        assert!(finished.report_delivered, "{finished:?}");
        assert!(
            team.messages()
                .await
                .iter()
                .any(|message| message.worker_id == audit_id),
            "the audit's report is recorded for the lead"
        );
        // The finished audit no longer counts against the slots. The release runs
        // after the finish is persisted, so poll instead of racing it.
        eventually(|| async { (team.live.lock().await.is_empty()).then_some(()) }).await;
        // The freed slot dispatches a fresh audit with no manual stop
        // (a different id prefix: the finished audit's branch stays).
        team.audit_dispatch(&target.id, "audittwo001", None, None, None)
            .await
            .expect("the released slot dispatches a fresh audit");
        team.shutdown().await;
    })
    .await;
}

/// An audit that wrote its findings as its final message instead of calling
/// `message_parent` still delivers a report (bug 2026-11-16): the pump takes
/// the turn's final assistant text, records it as the report — the same
/// `TeamMessage` and the same forwarded `message_parent` call — before the
/// turn's `Finished` event, so the lead reads the report notice first and the
/// audit frees its slot in the same pass.
#[tokio::test]
async fn an_audit_ending_with_plain_text_delivers_it_as_its_report() {
    crate::mnemo2::test_budget::within_budget("an_audit_ending_with_plain_text_delivers_it_as_its_report", async move {
        const FINDINGS: &str = "Audit findings: none.";
        let (fixture, _notices) = nudge_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings::default(),
            None,
            vec![vec![
                // The audit writes its findings and ends its turn: it never
                // calls message_parent (the fourthAud1 case).
                mnemo::provider::LlmEvent::TextDelta {
                    text: FINDINGS.to_string(),
                },
                mnemo::provider::LlmEvent::Finish {
                    reason: mnemo::provider::FinishReason::Stop,
                },
            ]],
        )
        .await;
        let team = &fixture.team;
        // The forwarded event stream: its order is the order of the lead's
        // notices.
        let mut events = team.subscribe();
        // One slot: the audit itself is the only worker that may hold it.
        team.persistence.slots.store(1, Ordering::SeqCst);
        let mut target = worker(fixture._root.path(), "target00001");
        target.plan_id = Some(fixture.plan_id.clone());
        target.plan_step = Some(0);
        provision_agent_worktree(
            fixture.git.as_git(),
            fixture._root.path().to_path_buf(),
            target.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the target checkout");
        team.records.lock().await.push(target.clone());

        let (audit, reused) = team
            .audit_dispatch(&target.id, "auditworker1", None, None, None)
            .await
            .expect("dispatch the audit into the one slot");
        assert!(!reused, "a fresh audit is not a reuse");
        let audit_id = audit.id.clone();
        let finished = eventually(|| async {
            let record = team.worker(&audit_id).await.ok()?;
            (record.status == WorkerStatus::Completed && record.report_delivered)
                .then_some(record)
        })
        .await;
        // The plain-text turn delivered a report, exactly as a message_parent
        // call would have.
        assert!(finished.report_delivered, "{finished:?}");
        let reports: Vec<_> = team
            .messages()
            .await
            .into_iter()
            .filter(|message| message.worker_id == audit_id)
            .collect();
        assert_eq!(
            reports.len(),
            1,
            "one report, not an empty or repeated one: {reports:?}"
        );
        assert_eq!(reports[0].text, FINDINGS, "{reports:?}");
        // The report notice precedes the adjudication notice: the pump forwards
        // the report as a `message_parent` call before the turn's `Finished`
        // event.
        let forwarded = forwarded_until_finished(&mut events).await;
        let report_at = forwarded
            .iter()
            .position(|event| {
                matches!(
                    event,
                    SerializableAgentEvent::HostToolCall { name, .. }
                        if name.as_str() == "message_parent"
                )
            })
            .unwrap_or_else(|| {
                panic!("the report is forwarded as a message_parent call: {forwarded:?}")
            });
        let finished_at = forwarded
            .iter()
            .position(|event| matches!(event, SerializableAgentEvent::Finished { .. }))
            .unwrap_or_else(|| panic!("the turn's finish is forwarded: {forwarded:?}"));
        assert!(
            report_at < finished_at,
            "the report notice precedes the adjudication notice: {forwarded:?}"
        );
        // The reported audit released its session in the same pass.
        eventually(|| async { (team.live.lock().await.is_empty()).then_some(()) }).await;
        // The freed slot dispatches a fresh audit with no manual stop.
        team.audit_dispatch(&target.id, "audittwo001", None, None, None)
            .await
            .expect("the released slot dispatches a fresh audit");
        team.shutdown().await;
    })
    .await;
}

/// An audit that ends its turn with no text at all is asked for its report
/// (bug 2026-11-16): one automatic host message tells it to send its findings
/// through `message_parent`, and its session stays available to answer
/// instead of being released with nothing delivered.
#[tokio::test]
async fn an_audit_ending_silently_is_asked_for_its_report_once() {
    crate::mnemo2::test_budget::within_budget("an_audit_ending_silently_is_asked_for_its_report_once", async move {
        const ASK: &str = "Your audit report did not reach the lead. Send your complete findings with message_parent now, then end your turn.";
        let (fixture, _notices) = nudge_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings::default(),
            None,
            vec![
                // The audit's first turn ends with no text and no report.
                vec![mnemo::provider::LlmEvent::Finish {
                    reason: mnemo::provider::FinishReason::Stop,
                }],
            ],
        )
        .await;
        let team = &fixture.team;
        team.persistence.slots.store(1, Ordering::SeqCst);
        let mut target = worker(fixture._root.path(), "target00001");
        target.plan_id = Some(fixture.plan_id.clone());
        target.plan_step = Some(0);
        provision_agent_worktree(
            fixture.git.as_git(),
            fixture._root.path().to_path_buf(),
            target.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the target checkout");
        team.records.lock().await.push(target.clone());

        let (audit, _reused) = team
            .audit_dispatch(&target.id, "auditworker1", None, None, None)
            .await
            .expect("dispatch the audit into the one slot");
        let audit_id = audit.id.clone();
        let asked = eventually(|| async {
            let record = team.worker(&audit_id).await.ok()?;
            (!record.inbox.is_empty()).then_some(record)
        })
        .await;
        // One automatic message, from the host, with the decided words.
        assert_eq!(asked.inbox.len(), 1, "one automatic ask: {asked:?}");
        assert_eq!(asked.inbox[0].sender, MessageSender::Mnemo, "{asked:?}");
        assert_eq!(asked.inbox[0].kind, InboxKind::Prompt, "{asked:?}");
        assert_eq!(asked.inbox[0].text, ASK, "{asked:?}");
        // The silent turn delivered no empty report, and its session was not
        // released: the ask's follow-up turn (the scripted default "done" text)
        // is what carries the report and frees the slot.
        let finished = eventually(|| async {
            let record = team.worker(&audit_id).await.ok()?;
            (record.status == WorkerStatus::Completed && record.report_delivered)
                .then_some(record)
        })
        .await;
        assert!(finished.report_delivered, "{finished:?}");
        let reports: Vec<_> = team
            .messages()
            .await
            .into_iter()
            .filter(|message| message.worker_id == audit_id)
            .collect();
        assert_eq!(
            reports.len(),
            1,
            "the silent turn delivered no report: {reports:?}"
        );
        assert_eq!(
            reports[0].text, "done",
            "the ask's follow-up turn carried the report: {reports:?}"
        );
        let final_record = team.worker(&audit_id).await.expect("the audit record");
        assert_eq!(
            final_record.inbox.len(),
            1,
            "exactly one ask, never a second: {final_record:?}"
        );
        team.shutdown().await;
    })
    .await;
}

/// A finished audit never comes back (plan 5779641): resume, compact,
/// model change and message are all refused with the same words.
#[tokio::test]
async fn finished_audit_cannot_be_resumed() {
    crate::mnemo2::test_budget::within_budget("finished_audit_cannot_be_resumed", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let mut audit = worker(root.path(), "auditworker1");
        audit.kind = "audit".to_string();
        audit.status = WorkerStatus::Completed;
        audit.report_delivered = true;
        let team = open_test_team(&git, root.path(), state.path(), vec![audit]).await;
        let refusal = "audit worker 'auditworker1' already delivered its report; dispatch a new audit with team_audit_dispatch";
        let error = team
            .resume("auditworker1")
            .await
            .expect_err("resume refuses a finished audit");
        assert_eq!(error, refusal);
        let error = team
            .compact("auditworker1")
            .await
            .expect_err("compact refuses a finished audit");
        assert_eq!(error, refusal);
        let error = team
            .change_model("auditworker1", None, None, ChangeSource::User)
            .await
            .expect_err("change_model refuses a finished audit");
        assert_eq!(error, refusal);
        let error = team
            .message(
                "auditworker1",
                "one more look at the diff".to_string(),
                MessageSender::User,
            )
            .await
            .expect_err("message refuses a finished audit");
        assert_eq!(error, refusal);
        team.set_catalog(
            vec![lead_model("scripted-difficult")],
            tiers_dto! {
                difficult: vec!["test/scripted-difficult".into()],
                average: Vec::new(),
                simple: Vec::new(),
            },
            Vec::new(),
        );
        let result = team
            .handle_lead_host_tool(
                "team_resume",
                json!({"worker_id": "auditworker1", "tier": "high"}),
            )
            .await;
        assert!(!result.success);
        assert!(result.output.contains(refusal), "{}", result.output);
        team.shutdown().await;
    })
    .await;
}

/// The other side of the coin: an audit that failed before it reported
/// keeps today's resume path — the lead can still bring it back.
#[tokio::test]
async fn audit_that_failed_before_reporting_can_still_be_resumed() {
    crate::mnemo2::test_budget::within_budget("audit_that_failed_before_reporting_can_still_be_resumed", async move {
        let (fixture, _notices) = nudge_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings::default(),
            None,
            vec![vec![
                mnemo::provider::LlmEvent::TextDelta {
                    text: "done".to_string(),
                },
                mnemo::provider::LlmEvent::Finish {
                    reason: mnemo::provider::FinishReason::Stop,
                },
            ]],
        )
        .await;
        let team = &fixture.team;
        let mut audit = worker(fixture._root.path(), "auditworker1");
        audit.kind = "audit".to_string();
        audit.status = WorkerStatus::Failed;
        audit.error = Some("the audit's turn failed before any report".to_string());
        provision_agent_worktree(
            fixture.git.as_git(),
            fixture._root.path().to_path_buf(),
            audit.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the audit checkout");
        team.records.lock().await.push(audit.clone());
        let resumed = team
            .resume("auditworker1")
            .await
            .expect("a failed audit can still be resumed");
        assert_eq!(resumed.status, WorkerStatus::Idle, "{resumed:?}");
        team.shutdown().await;
    })
    .await;
}

/// An audit whose session cannot start is reported as a terminal failure the
/// lead can act on: the record lands Failed with the reason (never a stuck
/// Dispatching), and re-dispatching the same reviewer retries instead of
/// silently doing nothing (team/audit.rs 82%).
#[tokio::test]
async fn an_audit_worker_that_fails_still_reports_a_terminal_state() {
    crate::mnemo2::test_budget::within_budget("an_audit_worker_that_fails_still_reports_a_terminal_state", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let plans_dir = root.path().join(".coding/plans");
        std::fs::create_dir_all(&plans_dir).expect("plans dir");
        let board = PlanBoard::new(&plans_dir, root.path().join(".coding/reviews"));
        let plan = board
            .create(mnemo::app::plan_board::PlanDraft {
                title: "Audited plan".into(),
                goal: "Report the failure".into(),
                context: "verified: src-tauri/src/mnemo2/team/tests.rs drives the audit".into(),
                steps: vec!["**Report** the audit failure in src-tauri/src/mnemo2/team/audit.rs".into()],
                acceptance: vec!["The failed audit is Failed, not Dispatching".into()],
                ..Default::default()
            })
            .expect("create the plan");
        let mut record = worker(root.path(), "audited00001");
        record.plan_id = Some(plan.id.clone());
        record.plan_step = Some(0);
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            record.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the worker checkout");
        let team = open_test_team(&git, root.path(), state.path(), vec![record.clone()]).await;
        let team = std::sync::Arc::new(team);
        team.attach_board(std::sync::Arc::new(board));
        // A catalog whose only entry the engine cannot resolve: the audit's
        // session spawn fails after its record is stored.
        team.set_catalog(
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

        let error = team
            .audit_dispatch(&record.id, "auditworker1", Some("broken".into()), None, None)
            .await
            .expect_err("a session that cannot start fails the audit");
        assert!(
            error.contains("could not spawn the worker session"),
            "the dispatch error names the failed start: {error}"
        );
        let audit = team.worker("auditworker1").await.expect("the failed audit");
        assert_eq!(audit.kind, "audit", "{audit:?}");
        assert_eq!(audit.status, WorkerStatus::Failed, "{audit:?}");
        assert!(
            audit
                .error
                .as_deref()
                .is_some_and(|text| text.contains("could not spawn the worker session")),
            "the terminal record carries the reason: {:?}",
            audit.error
        );
        // Failed-and-stopped is terminal, so the same reviewer is reusable: the
        // retry reaches the start again instead of tripping over a Dispatching
        // record that never left its start.
        let retried = team
            .audit_dispatch(&record.id, "auditworker1", Some("broken".into()), None, None)
            .await
            .expect_err("the retry re-runs the failed start");
        assert!(
            retried.contains("could not spawn the worker session"),
            "the retry re-runs the failed start rather than refusing or reusing a stuck record: {retried}"
        );
        assert!(!retried.contains("ended without a usable report"), "{retried}");
        assert_eq!(
            team.worker("auditworker1").await.expect("the audit").status,
            WorkerStatus::Failed
        );
        team.shutdown().await;
    })
    .await;
}

/// Ledgers written before `report_delivered` existed decode without it;
/// a `Completed` audit from such a ledger still counts as finished.
#[tokio::test]
async fn legacy_completed_audit_counts_as_finished() {
    crate::mnemo2::test_budget::within_budget("legacy_completed_audit_counts_as_finished", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let mut audit = worker(root.path(), "auditworker1");
        audit.kind = "audit".to_string();
        audit.status = WorkerStatus::Completed;
        // The on-disk ledger predates the field: serialize and strip it.
        let mut value = serde_json::to_value(&audit).expect("serialize the audit");
        value
            .as_object_mut()
            .expect("the record serializes as an object")
            .remove("report_delivered");
        let legacy: WorkerRecord =
            serde_json::from_value(value).expect("decode the legacy ledger");
        assert!(!legacy.report_delivered, "{legacy:?}");
        assert!(audit_finished(&legacy), "{legacy:?}");
        let team = open_test_team(&git, root.path(), state.path(), vec![legacy]).await;
        let error = team
            .resume("auditworker1")
            .await
            .expect_err("resume refuses a legacy completed audit");
        assert_eq!(
            error,
            "audit worker 'auditworker1' already delivered its report; dispatch a new audit with team_audit_dispatch"
        );
        team.shutdown().await;
    })
    .await;
}

/// A finished audit waits on nobody, so the session-start summary must not count it. An implementation worker awaiting review and an audit that failed before reporting still wait on the lead.
#[tokio::test]
async fn external_summary_does_not_count_finished_audits() {
    crate::mnemo2::test_budget::within_budget("external_summary_does_not_count_finished_audits", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let mut finished = worker(root.path(), "auditworker1");
        finished.kind = "audit".to_string();
        finished.status = WorkerStatus::Completed;
        finished.report_delivered = true;
        let mut reviewing = worker(root.path(), "implworker01");
        reviewing.status = WorkerStatus::Completed;
        let mut failed_audit = worker(root.path(), "auditworker2");
        failed_audit.kind = "audit".to_string();
        failed_audit.status = WorkerStatus::Failed;
        let team = open_test_team(&git, root.path(), state.path(), vec![finished, reviewing, failed_audit]).await;
        let summary = team.external_summary().await;
        assert!(summary.contains("2 waiting on you"), "{summary}");
        assert!(summary.contains("3 total"), "{summary}");
        team.shutdown().await;
    })
    .await;
}


/// A reviewed, checked worker on a board plan, ready for the merge-time
/// spec-hygiene gate (plan 95b64c9b, step 8); its diff is `changes`.
///
/// Real git: the gate reads the unified diff through `Git::run`, which the
/// in-memory fake does not answer.
async fn spec_hygiene_fixture(
    worker_id: &str,
    step: &str,
    no_spec_impact: Option<&str>,
    changes: &[(&str, String)],
    config_yaml: Option<&str>,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<TeamRuntime>,
    WorkerRecord,
    Arc<PlanBoard>,
) {
    let git = TestGit::Real;
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&git, root.path());
    // A merge refuses main, so the fixture merges on a real lead branch.
    git.create_branch(root.path(), "wt/lead");
    let plans_dir = root.path().join(".coding").join("plans");
    std::fs::create_dir_all(&plans_dir).expect("plans dir");
    let board = Arc::new(PlanBoard::new(
        &plans_dir,
        root.path().join(".coding").join("reviews"),
    ));
    let plan = board
        .create(mnemo::app::plan_board::PlanDraft {
            title: "Spec hygiene".into(),
            goal: "Merge under the spec gate".into(),
            context: "Why: the merge gate reads the spec files (src/app/plan_board.rs).\n\
                      Constraint: keep the CLI flags.\nVerify: cargo test."
                .into(),
            steps: vec![step.to_string()],
            no_spec_impact: no_spec_impact.map(str::to_string),
            ..Default::default()
        })
        .expect("create the plan");
    if let Some(yaml) = config_yaml {
        let dir = root.path().join(".coding").join("openspec");
        std::fs::create_dir_all(&dir).expect("openspec dir");
        std::fs::write(dir.join("config.yaml"), yaml).expect("config.yaml");
    }
    let mut record = worker(root.path(), worker_id);
    record.plan_id = Some(plan.id.clone());
    record.plan_step = Some(0);
    provision_agent_worktree(
        git.as_git(),
        root.path().to_path_buf(),
        record.id.clone(),
        "wt/lead".to_string(),
    )
    .await
    .expect("provision the worker worktree");
    // `.coding/` is gitignored in the test seed, and the spec a worker edits
    // lives under it: write and force-add each file so the diff really carries
    // the spec change the gate must see.
    for (path, contents) in changes {
        let file = record.worktree.join(path);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).expect("file dirs");
        }
        std::fs::write(&file, contents).expect("write the worker's file");
        lifecycle_git(&record.worktree, &["add", "-f", "--", *path]);
    }
    lifecycle_git(&record.worktree, &["commit", "-m", "worker change"]);
    let team = Arc::new(open_test_team(&git, root.path(), state.path(), vec![record.clone()]).await);
    team.attach_board(board.clone());
    team.review(&record.id, "spec gate".into(), Vec::new(), evidence())
        .await
        .expect("the review records");
    team.record_check(&record.id, "cargo test".into(), "passed".into(), None)
        .await
        .expect("record the check");
    (root, state, team, record, board)
}

/// A spec file a worker wrote by hand, valid enough for a close to parse.
const MONSTERS_SPEC: &str = "# monsters\n\n## Purpose\n\nMonsters exist.\n\n## Requirements\n\n### Requirement: Monsters spawn\n\nThe system SHALL spawn monsters.\n";

#[tokio::test]
#[ignore = "real-git tier"]
async fn merge_refuses_undeclared_spec_file_edit() {
    crate::mnemo2::test_budget::within_budget("merge_refuses_undeclared_spec_file_edit", async move {
        let (_root, _state, team, record, _board) = spec_hygiene_fixture(
            "spechygiene1",
            "**Update** the monster roster in .coding/openspec/specs/monsters/spec.md",
            None,
            &[(
                ".coding/openspec/specs/monsters/spec.md",
                MONSTERS_SPEC.to_string(),
            )],
            None,
        )
        .await;

        let error = team
            .merge(&record.id)
            .await
            .expect_err("the merge gate refuses an undeclared spec edit");
        assert!(
            error.contains(".coding/openspec/specs/monsters/spec.md"),
            "{error}"
        );
        assert!(error.contains("Spec edit: monsters — <note>"), "{error}");
        assert!(error.contains("plan_update spec_edits"), "{error}");
        let untouched = team.worker(&record.id).await.expect("the worker");
        assert_eq!(untouched.status, WorkerStatus::InReview, "{untouched:?}");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
#[ignore = "real-git tier"]
async fn merge_accepts_declared_spec_edit_and_records_it() {
    crate::mnemo2::test_budget::within_budget("merge_accepts_declared_spec_edit_and_records_it", async move {
            let (root, _state, team, record, _board) = spec_hygiene_fixture(
                "spechygiene2",
                "Spec edit: monsters — roster table updated (.coding/openspec/specs/monsters/spec.md)",
                None,
                &[(
                    ".coding/openspec/specs/monsters/spec.md",
                    MONSTERS_SPEC.to_string(),
                )],
                None,
            )
            .await;

            let merged = team
                .merge(&record.id)
                .await
                .expect("a declared spec edit merges");
            assert_eq!(merged.status, WorkerStatus::Merged, "{merged:?}");
            let board_json = std::fs::read_to_string(
                root.path().join(".coding").join("plans").join("board.json"),
            )
            .expect("board.json");
            assert!(board_json.contains("\"monsters\""), "{board_json}");
            assert!(board_json.contains("roster table updated"), "{board_json}");
            team.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
#[ignore = "real-git tier"]
async fn merge_under_no_spec_impact_with_signals_needs_reason() {
    crate::mnemo2::test_budget::within_budget("merge_under_no_spec_impact_with_signals_needs_reason", async move {
            let (_root, _state, team, record, _board) = spec_hygiene_fixture(
                "spechygiene3",
                "**Add** a widget in src/lib.rs",
                Some("no behaviour a spec describes"),
                &[("src/lib.rs", "pub struct Widget;\n".to_string())],
                None,
            )
            .await;

            let error = team
                .merge(&record.id)
                .await
                .expect_err("a no-spec-impact plan that adds a public type needs a reason");
            assert!(error.contains("declared no spec impact"), "{error}");
            assert!(error.contains("src/lib.rs"), "{error}");
            assert!(error.contains("spec_impact_reason"), "{error}");
            let untouched = team.worker(&record.id).await.expect("the worker");
            assert_eq!(untouched.status, WorkerStatus::InReview, "{untouched:?}");
            team.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
#[ignore = "real-git tier"]
async fn merge_with_reason_records_decision_and_merges() {
    crate::mnemo2::test_budget::within_budget("merge_with_reason_records_decision_and_merges", async move {
            let (root, _state, team, record, _board) = spec_hygiene_fixture(
                "spechygiene4",
                "**Add** a widget in src/lib.rs",
                Some("no behaviour a spec describes"),
                &[("src/lib.rs", "pub struct Widget;\n".to_string())],
                None,
            )
            .await;

            let merged = team
                .merge_with_reason(
                    &record.id,
                    false,
                    Some("the widget is internal plumbing, not behaviour any spec describes"),
                )
                .await
                .expect("a confirmed no-spec-impact plan merges");
            assert_eq!(merged.status, WorkerStatus::Merged, "{merged:?}");
            let plan_id = record.plan_id.clone().expect("the plan");
            let plan_text = std::fs::read_to_string(
                root.path()
                    .join(".coding")
                    .join("plans")
                    .join(format!("{plan_id}.md")),
            )
            .expect("the plan file");
            assert!(
                plan_text.contains("spec impact none confirmed for spechygiene4"),
                "{plan_text}"
            );
            assert!(plan_text.contains("(signals: 1:"), "{plan_text}");
            team.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
#[ignore = "real-git tier"]
async fn merge_without_signals_needs_no_reason() {
    crate::mnemo2::test_budget::within_budget("merge_without_signals_needs_no_reason", async move {
        let (_root, _state, team, record, _board) = spec_hygiene_fixture(
            "spechygiene5",
            "**Write** the notes in docs/notes.md",
            Some("no behaviour a spec describes"),
            &[("docs/notes.md", "notes\n".to_string())],
            None,
        )
        .await;

        let merged = team
            .merge(&record.id)
            .await
            .expect("a diff without behaviour signals needs no reason");
        assert_eq!(merged.status, WorkerStatus::Merged, "{merged:?}");
        assert!(merged.spec_warnings.is_empty(), "{merged:?}");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
#[ignore = "real-git tier"]
async fn merge_warns_on_unowned_files() {
    crate::mnemo2::test_budget::within_budget("merge_warns_on_unowned_files", async move {
        let (_root, _state, team, record, _board) = spec_hygiene_fixture(
            "spechygiene6",
            "**Spawn** monsters in crates/fg_sim/src/world/dens.rs",
            None,
            &[(
                "crates/fg_sim/src/world/dens.rs",
                "pub fn dens() {}\n".to_string(),
            )],
            Some("source_roots:\n  - crates/*/src\n"),
        )
        .await;

        let merged = team
            .merge(&record.id)
            .await
            .expect("an unowned file is a warning, not a refusal");
        assert_eq!(merged.status, WorkerStatus::Merged, "{merged:?}");
        assert!(
            merged.spec_warnings.iter().any(|warning| warning
                == "Ownership warning: crates/fg_sim/src/world/dens.rs owned by no capability"),
            "{merged:?}"
        );
        team.shutdown().await;
    })
    .await;
}

/// A review that restates a proof finding keeps the stored tip line the
/// finding belongs to, so the waiver still names its tip; a detail the lead
/// already starts with a real `tip <sha>` line, and an ordinary finding's
/// detail, are stored as sent, while a sentence that merely starts with
/// "tip " still gets the stored line (plan 700f965f step 2).
#[tokio::test]
async fn a_review_that_restates_a_proof_finding_keeps_its_tip() {
    crate::mnemo2::test_budget::within_budget("a_review_that_restates_a_proof_finding_keeps_its_tip", async move {
        use crate::mnemo2::dispatch_routing::RoutingMode;
        let fixture = review_fixture(RoutingMode::Off, "prooftip00001").await;
        let stored_tip = "1111111111111111111111111111111111111111";
        let mut carried = open_finding("regression-proof-inconclusive");
        carried.severity = "low".to_string();
        carried.detail = format!("tip {stored_tip}\nthe proof could not decide");
        fixture
            .team
            .update_worker(&fixture.record.id, |worker| {
                worker.findings.push(carried);
            })
            .await;
        let mut restated = open_finding("regression-proof-inconclusive");
        restated.detail = "the proof could not decide without the fix".to_string();
        fixture
            .team
            .review(
                &fixture.record.id,
                "lead's review".into(),
                vec![restated],
                evidence(),
            )
            .await
            .expect("record the review");
        let worker = fixture.team.worker(&fixture.record.id).await.expect("worker");
        let finding = worker
            .findings
            .iter()
            .find(|finding| finding.id == "regression-proof-inconclusive")
            .expect("the restated proof finding is stored");
        assert_eq!(
            finding.detail,
            format!("tip {stored_tip}\nthe proof could not decide without the fix"),
            "the stored tip line stays in front of the lead's text"
        );
        // A lead's sentence that merely starts with "tip " is not a tip line.
        let mut sentence = open_finding("regression-proof-inconclusive");
        sentence.detail = "tip 1111111 does not build without the fix".to_string();
        fixture
            .team
            .review(
                &fixture.record.id,
                "lead's review with a sentence starting with tip".into(),
                vec![sentence],
                evidence(),
            )
            .await
            .expect("record the review");
        let worker = fixture.team.worker(&fixture.record.id).await.expect("worker");
        let finding = worker
            .findings
            .iter()
            .find(|finding| finding.id == "regression-proof-inconclusive")
            .expect("the proof finding is stored");
        assert_eq!(
            finding.detail,
            format!("tip {stored_tip}\ntip 1111111 does not build without the fix"),
            "a sentence starting with tip still gets the stored tip line"
        );
        let lead_tip = "2222222222222222222222222222222222222222";
        let mut with_tip = open_finding("regression-proof-inconclusive");
        with_tip.detail = format!("tip {lead_tip}\nthe lead's own note");
        fixture
            .team
            .review(
                &fixture.record.id,
                "lead's review with its own tip".into(),
                vec![with_tip],
                evidence(),
            )
            .await
            .expect("record the review");
        let worker = fixture.team.worker(&fixture.record.id).await.expect("worker");
        let finding = worker
            .findings
            .iter()
            .find(|finding| finding.id == "regression-proof-inconclusive")
            .expect("the proof finding is stored");
        assert_eq!(
            finding.detail,
            format!("tip {lead_tip}\nthe lead's own note"),
            "a lead's detail that starts with a tip line is stored as sent"
        );
        let mut ordinary = open_finding("finding1");
        ordinary.detail = "the whole ordinary detail".to_string();
        fixture
            .team
            .review(
                &fixture.record.id,
                "lead's review with an ordinary finding".into(),
                vec![ordinary],
                evidence(),
            )
            .await
            .expect("record the review");
        let worker = fixture.team.worker(&fixture.record.id).await.expect("worker");
        let finding = worker
            .findings
            .iter()
            .find(|finding| finding.id == "finding1")
            .expect("the ordinary finding is stored");
        assert_eq!(
            finding.detail, "the whole ordinary detail",
            "an ordinary finding's detail is stored as sent"
        );
        fixture.team.shutdown().await;
    })
    .await;
}
