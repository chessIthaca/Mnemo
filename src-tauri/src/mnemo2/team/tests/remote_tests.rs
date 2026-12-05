//! Hosts, remote agent workers, removal retries and reconcile.
use super::*;
// ---------------------------------------------------------------------------
// Remote Claude Code agent workers (plan 5e64ccd5, step 4): an agent-tier
// dispatch on a host that links an SSH connection answers with the
// claude_session block the lead starts there; without a link it stays local
// exactly as before.
// ---------------------------------------------------------------------------

/// A rig's team with the agent fixture's tiers (the high tier runs as the Claude
/// Code agent `opus`) and a one-step plan on its board, so an explicit high-tier
/// dispatch from the external lead settles on an agent worker. The plan board's
/// folder is returned too: the board reads it while the worker is dispatched.
async fn remote_agent_team(
    rig: &Rig,
) -> (
    std::sync::Arc<super::TeamRuntime>,
    String,
    tempfile::TempDir,
) {
    use mnemo::app::plan_board::{PlanBoard, PlanDraft};

    let team = rig.team().await;
    let mut dto = tiers_dto! {
        difficult: vec!["test/scripted-difficult".into()],
        average: vec!["test/scripted-average".into()],
        simple: vec!["test/scripted-simple".into()],
    };
    dto.tiers[3].claude_agent = Some("opus".into());
    team.set_catalog(
        vec![
            lead_model("scripted-difficult"),
            lead_model("scripted-average"),
            lead_model("scripted-simple"),
        ],
        dto,
        Vec::new(),
    );
    let plans = tempfile::tempdir().expect("plan board");
    let board = std::sync::Arc::new(PlanBoard::new(
        plans.path().join("plans"),
        plans.path().join("reviews"),
    ));
    let plan = board
        .create(PlanDraft {
            title: "Remote agent worker test".into(),
            goal: "Start a Claude Code agent worker on a paired host".into(),
            context: "A linked SSH connection is the user's approval to start it there.".into(),
            steps: vec![
                "Implement the requested remote behavior in src-tauri/src/mnemo2/team.rs and verify it with focused regression tests".into(),
            ],
            ..PlanDraft::default()
        })
        .expect("create the remote plan");
    team.attach_board(board);
    assert!(team.attach_external_lead());
    (team, plan.id, plans)
}

/// The `team_dispatch` args an external lead sends for one agent-tier step.
fn remote_agent_dispatch_args(plan_id: &str, worker_id: &str) -> serde_json::Value {
    serde_json::json!({
        "worker_id": worker_id,
        "plan_id": plan_id,
        "step": 1,
        "brief": "Implement the remote session watch",
        "tier": "high",
    })
}

/// A remote checkout for the record-level tests: node-a's pool checkout.
fn sample_remote_checkout(ssh: Option<&str>) -> super::record::RemoteCheckout {
    super::record::RemoteCheckout {
        node_id: "a".repeat(32),
        node_name: "node-a".to_string(),
        os: "windows".to_string(),
        project: "0123456789ab".to_string(),
        checkout: "pool-1".to_string(),
        path: "C:/node/checkouts/pool-1".to_string(),
        synced_tip: None,
        offline_since_ms: None,
        ssh: ssh.map(str::to_string),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn remote_agent_dispatch_answers_claude_session_block() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;
    // Linking the host to the connection is the user's approval to start Claude
    // workers there (plan decision D1 revised).
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    let answer = team
        .handle_lead_host_tool_from(
            "team_dispatch",
            remote_agent_dispatch_args(&plan_id, "remoteagent01"),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let answer_json: Value =
        serde_json::from_str(answer.output.lines().next().expect("the answer's JSON line"))
            .expect("the dispatch answer JSON");
    let result = &answer_json["result"];
    let block = &result["claude_session"];
    assert!(!block.is_null(), "the answer carries claude_session: {answer_json}");
    assert!(
        result["claude_agent"].is_null(),
        "a remote agent worker gets no local launch block: {answer_json}"
    );

    let record = team.worker("remoteagent01").await.expect("the worker record");
    let remote = record.remote.as_ref().expect("the worker runs on the host");
    assert_eq!(
        remote.node_id,
        team.remote.host("node-a").expect("the paired host").node_id
    );
    assert_eq!(remote.ssh.as_deref(), Some("studio-ssh"));
    assert!(
        record.launch_token.is_none(),
        "a remote session carries no launch token"
    );
    assert!(record.claude_session.is_none(), "no session id until the lead reports it");

    // Everything the lead passes to start_session, unchanged.
    assert_eq!(block["target"], "ssh");
    assert_eq!(block["host"], "studio-ssh");
    assert_eq!(block["cwd"], remote.path);
    assert_eq!(block["use_worktree"], false);
    assert_eq!(block["context"], "fresh");
    assert_eq!(block["initiation"], "user_asked");
    assert_eq!(block["name"], "mnemo-remoteagent01");
    assert_eq!(block["title"], "Mnemo remoteagent01: plan step 1");
    assert_eq!(block["model"], "opus");
    assert_eq!(block["effort"], Value::Null);
    assert_eq!(block["wake_when_done"], true);
    assert_eq!(block["background"], super::dispatch::REMOTE_SESSION_BACKGROUND);
    assert_eq!(block["worker_id"], "remoteagent01");
    assert_eq!(block["branch"], record.branch);
    assert_eq!(block["node"], "node-a");
    assert!(
        std::path::Path::new(remote.path.as_str()).is_dir(),
        "the session works in the node checkout: {}",
        remote.path
    );

    // The prompt opens with the marker the host's transcript watch finds the
    // session by, names the node checkout, and carries no token.
    let prompt = block["prompt"].as_str().expect("the prompt text");
    let marker = format!(
        "Mnemo worker remoteagent01 on branch {}: this Claude Code session runs on host node-a; Mnemo follows its transcript.",
        record.branch
    );
    assert!(prompt.starts_with(&marker), "{prompt}");
    let checkout_line = format!(
        "- This session runs in Mnemo's checkout {} on host node-a, on branch {}; commit your work there.",
        remote.path, record.branch
    );
    assert!(prompt.contains(&checkout_line), "{prompt}");
    assert!(prompt.contains("Never push"), "{prompt}");
    assert!(prompt.contains("git stash"), "{prompt}");
    assert!(prompt.contains("Implement the remote session watch"), "{prompt}");
    assert!(!prompt.contains("launch token"), "the remote prompt carries no token: {prompt}");

    // The output tells the lead how to start the session and report it back.
    assert!(
        answer.output.contains(
            "remoteagent01 runs on host node-a as a Claude Code session over SSH connection 'studio-ssh'."
        ),
        "{}",
        answer.output
    );
    assert!(answer.output.contains("call start_session"), "{}", answer.output);
    assert!(answer.output.contains("call team_agent_started"), "{}", answer.output);

    // Both halves of the answer carry the block.
    assert_eq!(
        answer.data.as_ref().expect("the answer data")["claude_session"]["prompt"].as_str(),
        Some(prompt),
        "data carries the same block"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn unlinked_agent_dispatch_keeps_claude_agent_block() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;

    let answer = team
        .handle_lead_host_tool_from(
            "team_dispatch",
            remote_agent_dispatch_args(&plan_id, "localtier01"),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let answer_json: Value =
        serde_json::from_str(answer.output.lines().next().expect("the answer's JSON line"))
            .expect("the dispatch answer JSON");
    let result = &answer_json["result"];

    let record = team.worker("localtier01").await.expect("the worker record");
    assert!(
        record.remote.is_none(),
        "an agent worker stays local while no host links an SSH connection"
    );
    let block = claude_agent_block(&record).expect("the dispatch answer's claude_agent block");
    assert_eq!(result["claude_agent"]["prompt"], block["prompt"]);

    // The unlinked answer is the answer it always was: the same keys, no
    // claude_session half, and no session-start text.
    let keys: Vec<&String> = result.as_object().expect("an answer object").keys().collect();
    assert_eq!(
        keys,
        vec!["claude_agent", "reused", "routing_note", "warnings", "worker"],
        "{answer_json}"
    );
    assert!(
        answer.data.as_ref().expect("the answer data").get("claude_session").is_none(),
        "data carries no claude_session key"
    );
    assert!(!answer.output.contains("start_session"), "{}", answer.output);
    assert!(!answer.output.contains("over SSH connection"), "{}", answer.output);
    assert!(
        record.launch_token.is_some(),
        "a local agent worker still carries its one-time launch token"
    );
}

#[tokio::test]
async fn remote_agent_worker_is_not_the_waiting_local_worker() {
    crate::mnemo2::test_budget::within_budget("remote_agent_worker_is_not_the_waiting_local_worker", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;

        let mut remote = worker(root.path(), "remoteagent01");
        remote.claude_agent = Some("opus".into());
        remote.status = WorkerStatus::Working;
        remote.remote = Some(sample_remote_checkout(Some("studio-ssh")));
        team.records.lock().await.push(remote);

        // No WorktreeCreate hook runs on the host, so a remote agent worker never
        // blocks the next local launch and the hook hands out no checkout for it.
        assert!(
            team.agent_gate_view().await.waiting.is_none(),
            "a remote agent worker is no waiting local worker"
        );
        assert_eq!(
            team.claim_agent_checkout("agent-remote01", None)
                .await
                .expect("the hook asks"),
            None,
            "the hook gets no checkout for a remote worker"
        );

        // The local counterpart is still the one waiting worker.
        let mut local = worker(root.path(), "localagent01");
        local.claude_agent = Some("opus".into());
        local.status = WorkerStatus::Working;
        team.records.lock().await.push(local);
        let view = team.agent_gate_view().await;
        assert_eq!(
            view.waiting.as_ref().map(|worker| worker.id.as_str()),
            Some("localagent01")
        );
        assert_eq!(
            team.claim_agent_checkout("agent-local001", None)
                .await
                .expect("the hook asks")
                .map(|(_, worker_id)| worker_id),
            Some("localagent01".to_string())
        );
    })
    .await;
}

#[tokio::test]
async fn remote_agent_workers_use_host_slots_not_local() {
    crate::mnemo2::test_budget::within_budget("remote_agent_workers_use_host_slots_not_local", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        let node_id = "a".repeat(32);

        let mut remote = worker(root.path(), "remoteagent01");
        remote.claude_agent = Some("opus".into());
        remote.status = WorkerStatus::Working;
        remote.remote = Some(sample_remote_checkout(Some("studio-ssh")));
        team.records.lock().await.push(remote);

        // A remote agent worker takes the host's slot, never this computer's.
        assert_eq!(
            team.active_workers_for_slots().await,
            0,
            "a remote agent worker takes no local slot"
        );
        assert_eq!(team.remote.busy_on(&node_id).await, 1, "the host counts it");

        // A local agent worker still takes a local slot, and no host slot.
        let mut local = worker(root.path(), "localagent01");
        local.claude_agent = Some("opus".into());
        local.status = WorkerStatus::Working;
        team.records.lock().await.push(local);
        assert_eq!(team.active_workers_for_slots().await, 1);
        assert_eq!(team.remote.busy_on(&node_id).await, 1);

        // Once the remote worker is finished, the host offers its slot again.
        team.update_worker("remoteagent01", |worker| {
            worker.status = WorkerStatus::Completed;
        })
        .await;
        assert_eq!(team.remote.busy_on(&node_id).await, 0);
    })
    .await;
}

/// The project's current tip, the base a node checkout is prepared on.
async fn remote_project_tip(team: &super::TeamRuntime) -> String {
    phase3::git_value(&team.workspace_root, &["rev-parse", "HEAD"])
        .await
        .expect("the project tip")
}

/// The paired host's node id.
fn remote_node_id(team: &super::TeamRuntime) -> String {
    team.remote
        .host("node-a")
        .expect("the paired host")
        .node_id
}

/// How long [`remove_checkout_dir`] waits out a transient Windows hold on a
/// checkout a test just prepared: a minute covers a lingering git child or a
/// slow on-access scanner without hanging a loaded test run.
const CHECKOUT_REMOVAL_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

/// Retry `op` only while it fails with a transient Windows hold — `os error 32`
/// (another process has a file open) or `os error 5` (access denied, which
/// Windows also returns for files an on-access scanner is reading) — backing
/// off until `budget` runs out. Every other error, and the last transient one
/// once the budget is spent, is returned at once.
fn retry_transient_removal<T>(
    budget: std::time::Duration,
    mut op: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_ACCESS_DENIED: i32 = 5;
    const FIRST_BACKOFF: std::time::Duration = std::time::Duration::from_millis(25);
    const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_millis(500);
    let deadline = std::time::Instant::now() + budget;
    let mut backoff = FIRST_BACKOFF;
    loop {
        match op() {
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION) | Some(ERROR_ACCESS_DENIED)
                ) && deadline.saturating_duration_since(std::time::Instant::now()) >= backoff =>
            {
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
            answer => return answer,
        }
    }
}

/// Remove a prepared node checkout, waiting out the transient Windows hold on
/// it (a freshly prepared checkout can briefly be held open by a lingering git
/// child or an on-access scanner) and failing with the last error afterwards.
fn remove_checkout_dir(path: &std::path::Path) {
    retry_transient_removal(CHECKOUT_REMOVAL_BUDGET, || std::fs::remove_dir_all(path))
        .unwrap_or_else(|error| panic!("remove the prepared checkout: {error}"));
}

#[test]
fn retry_transient_removal_waits_out_a_sharing_violation() {
    crate::mnemo2::test_budget::within_budget_sync("retry_transient_removal_waits_out_a_sharing_violation", move || {
        let mut attempts = 0;
        let answer = retry_transient_removal(std::time::Duration::from_secs(5), || {
            attempts += 1;
            match attempts {
                1 => Err(std::io::Error::from_raw_os_error(32)),
                2 => Err(std::io::Error::from_raw_os_error(5)),
                _ => Ok(attempts),
            }
        });
        assert_eq!(answer.expect("the third attempt succeeds"), 3);
        assert_eq!(
            attempts, 3,
            "a sharing violation and an access denial are both retried"
        );
    });
}

#[test]
fn retry_transient_removal_gives_up_with_the_last_transient_error() {
    crate::mnemo2::test_budget::within_budget_sync("retry_transient_removal_gives_up_with_the_last_transient_error", move || {
        let mut attempts = 0;
        let error = retry_transient_removal(std::time::Duration::from_millis(150), || {
            attempts += 1;
            let code = if attempts == 1 { 32 } else { 5 };
            Err::<(), _>(std::io::Error::from_raw_os_error(code))
        })
        .expect_err("a hold that never lifts fails");
        assert_eq!(
            error.raw_os_error(),
            Some(5),
            "the last transient error is the one reported"
        );
        assert!(
            (2..=8).contains(&attempts),
            "a spent budget stops the retries after a bounded count: {attempts}"
        );
    });
}

#[test]
fn retry_transient_removal_fails_at_once_on_another_error() {
    crate::mnemo2::test_budget::within_budget_sync("retry_transient_removal_fails_at_once_on_another_error", move || {
        let mut attempts = 0;
        let error = retry_transient_removal(std::time::Duration::from_secs(5), || {
            attempts += 1;
            Err::<(), _>(std::io::Error::from_raw_os_error(1))
        })
        .expect_err("an error that is not a transient hold fails");
        assert_eq!(attempts, 1, "os error 1 is not retried");
        assert_eq!(error.raw_os_error(), Some(1));
    });
}

/// Put a plain file where the worker's node checkout would go, so the next
/// `checkout.prepare` for its branch fails on the node; returns that path.
async fn block_node_checkout(
    team: &super::TeamRuntime,
    worker_id: &str,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let branch = agent_branch(worker_id);
    let node_id = remote_node_id(team);
    // No record names this checkout: reserve its branch, as a dispatch does,
    // so the host reconciler never releases (and holds open) the directory
    // while the test removes it.
    team.remote.reserve(&node_id, &branch);
    let checkout = team
        .remote
        .prepare_checkout(&node_id, &branch, &remote_project_tip(team).await, false)
        .await
        .expect("a node checkout to break");
    remove_checkout_dir(std::path::Path::new(&checkout.path));
    std::fs::write(&checkout.path, "not a checkout").expect("block the checkout path");
    team.remote.release_reservation(&node_id, &branch);
    let path = std::path::PathBuf::from(&checkout.path);
    let home = std::path::Path::parent(path.parent().expect("the checkouts dir"))
        .expect("the node home");
    let repo = home
        .join("repos")
        .join(format!("{}.git", team.remote.project()));
    (path, repo)
}

/// Undo [`block_node_checkout`]: free the path and prune the node's stale
/// worktree entry, exactly as the node repairs itself after a deleted pool.
async fn unblock_node_checkout(blocked: &(std::path::PathBuf, std::path::PathBuf)) {
    std::fs::remove_file(&blocked.0).expect("free the checkout path");
    let text = blocked.1.to_string_lossy().into_owned();
    phase3::git_value(
        blocked.1.parent().expect("the node home"),
        &["--git-dir", &text, "worktree", "prune"],
    )
    .await
    .expect("prune the node's worktrees");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn dispatch_agent_fallback_respects_the_waiting_worker() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    // One local agent worker already waits for its agent: the one
    // WorktreeCreate hook cannot tell two checkouts apart.
    let scratch = tempfile::tempdir().expect("scratch");
    let mut waiting = worker(scratch.path(), "waiting01");
    waiting.claude_agent = Some("opus".into());
    waiting.status = WorkerStatus::Working;
    waiting.brief_sent = true;
    team.records.lock().await.push(waiting);
    team.persist().await.expect("persist the waiting worker");

    // The node's checkout cannot be prepared, so the unpinned dispatch falls
    // back to this computer — where a second waiting agent worker must not
    // start.
    let blocked = block_node_checkout(&team, "fallback01").await;
    let answer = team
        .handle_lead_host_tool_from(
            "team_dispatch",
            remote_agent_dispatch_args(&plan_id, "fallback01"),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!answer.success, "the fallback must refuse: {}", answer.output);
    let refusal = team
        .agent_launch_refusal_for(None, false)
        .await
        .expect("the waiting worker still refuses a launch");
    let expected =
        format!("{refusal}; retry with the same worker ID once the waiting worker is launched");
    assert_eq!(answer.output, expected);

    let record = team.worker("fallback01").await.expect("the worker record");
    assert_eq!(record.status, WorkerStatus::Failed);
    assert_eq!(record.error.as_deref(), Some(expected.as_str()));
    assert!(
        record.claude_agent.is_none(),
        "the fallback started no second waiting agent worker: {}",
        record.error.as_deref().unwrap_or_default()
    );
    assert!(record.remote.is_none());
    let waiting_workers = team
        .records
        .lock()
        .await
        .iter()
        .filter(|worker| super::agent_watch::waits_for_local_agent(worker))
        .map(|worker| worker.id.clone())
        .collect::<Vec<_>>();
    assert_eq!(waiting_workers, vec!["waiting01".to_string()]);

    unblock_node_checkout(&blocked).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn agent_retry_after_busy_slots_stays_an_agent() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    // The node's checkout cannot be prepared and this computer has no free
    // slot: the unpinned fallback refuses.
    let blocked = block_node_checkout(&team, "busyslots01").await;
    team.persistence
        .slots
        .store(0, std::sync::atomic::Ordering::SeqCst);
    let args = remote_agent_dispatch_args(&plan_id, "busyslots01");
    let first = team
        .handle_lead_host_tool_from("team_dispatch", args.clone(), MessageSender::ExternalLead)
        .await;
    assert!(!first.success, "the fallback must refuse: {}", first.output);
    assert_eq!(first.output, "all 0 worker slots are busy");

    // The refusal fails the record: it never stays Dispatching.
    let failed = team.worker("busyslots01").await.expect("the failed record");
    assert_eq!(failed.status, WorkerStatus::Failed);
    assert_eq!(failed.error.as_deref(), Some("all 0 worker slots are busy"));
    assert!(failed.claude_agent.is_none(), "the step never started");
    assert!(!failed.brief_sent);

    // The node is back: the retry takes the agent path again.
    unblock_node_checkout(&blocked).await;
    team.persistence
        .slots
        .store(8, std::sync::atomic::Ordering::SeqCst);
    let retry = team
        .handle_lead_host_tool_from("team_dispatch", args, MessageSender::ExternalLead)
        .await;
    assert!(retry.success, "{}", retry.output);
    let record = team.worker("busyslots01").await.expect("the retried record");
    assert_eq!(record.claude_agent.as_deref(), Some("opus"));
    assert!(record.remote.is_some(), "the retry runs on the node");
    assert!(team.live.lock().await.is_empty(), "no Mnemo session started");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn agent_retry_with_auto_tier_stays_an_agent() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    let blocked = block_node_checkout(&team, "autotier01").await;
    let mut args = remote_agent_dispatch_args(&plan_id, "autotier01");
    args["host"] = serde_json::json!("node-a");
    let first = team
        .handle_lead_host_tool_from("team_dispatch", args.clone(), MessageSender::ExternalLead)
        .await;
    assert!(!first.success, "the first dispatch fails to prepare: {}", first.output);
    let failed = team.worker("autotier01").await.expect("the failed record");
    assert_eq!(failed.status, WorkerStatus::Failed);
    assert!(failed.claude_agent.is_none());

    // The retry asks for tier "auto": it means the tier the record settled on,
    // so the step stays an agent worker.
    unblock_node_checkout(&blocked).await;
    args["tier"] = serde_json::json!("auto");
    let retry = team
        .handle_lead_host_tool_from("team_dispatch", args, MessageSender::ExternalLead)
        .await;
    assert!(retry.success, "{}", retry.output);
    let record = team.worker("autotier01").await.expect("the retried record");
    assert_eq!(
        record.claude_agent.as_deref(),
        Some("opus"),
        "an auto-tier retry stayed an agent worker"
    );
    assert!(record.remote.is_some());
    assert!(team.live.lock().await.is_empty(), "no Mnemo session started");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn agent_retry_on_node_respects_the_cap() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    let blocked = block_node_checkout(&team, "capretry01").await;
    let mut args = remote_agent_dispatch_args(&plan_id, "capretry01");
    args["host"] = serde_json::json!("node-a");
    let first = team
        .handle_lead_host_tool_from("team_dispatch", args.clone(), MessageSender::ExternalLead)
        .await;
    assert!(!first.success, "the first dispatch fails to prepare: {}", first.output);
    unblock_node_checkout(&blocked).await;

    // The cap is reached by running agent workers meanwhile.
    let scratch = tempfile::tempdir().expect("scratch");
    for index in 0..super::agent_watch::AGENT_WORKER_CAP {
        let mut running = worker(scratch.path(), &format!("running{index:02}"));
        running.claude_agent = Some("opus".into());
        running.claude_agent_id = Some(format!("agent-{index}"));
        running.status = WorkerStatus::Working;
        running.brief_sent = true;
        team.records.lock().await.push(running);
    }
    let refusal = team
        .agent_launch_refusal_for(None, true)
        .await
        .expect("the cap refuses");
    let retry = team
        .handle_lead_host_tool_from("team_dispatch", args, MessageSender::ExternalLead)
        .await;
    assert!(!retry.success, "the retry must refuse: {}", retry.output);
    assert!(retry.output.contains(&refusal), "{}", retry.output);
    let record = team.worker("capretry01").await.expect("the record");
    assert_eq!(record.status, WorkerStatus::Failed);
    assert!(record.claude_agent.is_none());
    assert!(record.remote.is_none(), "no node checkout was prepared");
}

// ---------------------------------------------------------------------------
// Remote Claude Code agent workers (plan 5e64ccd5, step 6): a lost node link
// only marks a remote agent worker offline (its SSH session does not depend on
// the link), and a revoke fails it with the stop-the-session text.
// ---------------------------------------------------------------------------

/// Every notice the team has sent since `signals` was last drained, as
/// `(key, text)`.
fn drain_host_notices(signals: &mut broadcast::Receiver<BoardSignal>) -> Vec<(String, String)> {
    let mut notices = Vec::new();
    while let Ok(signal) = signals.try_recv() {
        if let BoardSignal::Notice { key, text } = signal {
            notices.push((key, text));
        }
    }
    notices
}

/// A running remote agent worker on `node_id`, its session known.
fn remote_agent_record(root: &std::path::Path, id: &str, node_id: &str) -> WorkerRecord {
    let mut record = worker(root, id);
    record.claude_agent = Some("opus".into());
    record.claude_session = Some(format!("session-{id}"));
    record.status = WorkerStatus::Working;
    let mut remote = sample_remote_checkout(Some("studio-ssh"));
    remote.node_id = node_id.to_string();
    record.remote = Some(remote);
    record
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn remote_agent_worker_survives_link_loss_past_budget() {
    let rig = Rig::start().await;
    let team = rig.team().await;
    let mut signals = team.signals.subscribe();
    // Zero budget: the next poll is past it, with no wall-clock window.
    team.remote.set_outage_budget(std::time::Duration::ZERO);

    // The worker's node is not connected: its link is lost.
    let lost_node = "d".repeat(32);
    let record = remote_agent_record(team.workspace_root.as_path(), "remoteagent01", &lost_node);
    team.records.lock().await.push(record);

    team.poll_hosts().await;
    let marked_at = {
        let records = team.records.lock().await;
        let stored = records
            .iter()
            .find(|stored| stored.id == "remoteagent01")
            .expect("the worker record");
        assert_eq!(stored.status, WorkerStatus::Working);
        stored
            .remote
            .as_ref()
            .and_then(|remote| remote.offline_since_ms)
            .expect("the lost host is marked")
    };
    let offline: Vec<(String, String)> = drain_host_notices(&mut signals)
        .into_iter()
        .filter(|(key, _)| key == "host-offline:remoteagent01")
        .collect();
    assert_eq!(offline.len(), 1, "one offline notice: {offline:?}");
    assert!(
        offline[0].1.contains("lost its host node-a")
            && offline[0].1.contains("may keep working")
            && offline[0].1.contains("remoteagent01"),
        "the offline notice names the host and the worker: {}",
        offline[0].1
    );

    // Backdate the mark so the next polls are unambiguously past the (zero)
    // outage budget: a Mnemo worker would fail there. The polls must neither
    // renew nor clear it for an agent worker.
    let backdated = marked_at.saturating_sub(60_000);
    team.update_worker("remoteagent01", |worker| {
        if let Some(remote) = worker.remote.as_mut() {
            remote.offline_since_ms = Some(backdated);
        }
    })
    .await;
    team.poll_hosts().await;
    team.poll_hosts().await;
    {
        let records = team.records.lock().await;
        let stored = records
            .iter()
            .find(|stored| stored.id == "remoteagent01")
            .expect("the worker record");
        assert_eq!(
            stored.status,
            WorkerStatus::Working,
            "an agent worker is never failed for a lost link: {:?}",
            stored.error
        );
        assert!(stored.error.is_none());
        assert_eq!(
            stored.remote.as_ref().and_then(|remote| remote.offline_since_ms),
            Some(backdated),
            "the mark stays and is not renewed"
        );
    }
    let later = drain_host_notices(&mut signals);
    assert!(
        later.iter().all(|(key, _)| !key.starts_with("host-lost:")),
        "no lost-host failure notice: {later:?}"
    );
    assert!(
        later.iter().all(|(key, _)| key != "host-offline:remoteagent01"),
        "the offline notice is sent once: {later:?}"
    );

    // The host comes back: the mark clears and the lead hears it.
    team.update_worker("remoteagent01", |worker| {
        if let Some(remote) = worker.remote.as_mut() {
            remote.node_id = remote_node_id(&team);
        }
    })
    .await;
    team.poll_hosts().await;
    let stored = team.worker("remoteagent01").await.expect("the worker record");
    assert_eq!(stored.status, WorkerStatus::Working);
    assert_eq!(
        stored.remote.as_ref().and_then(|remote| remote.offline_since_ms),
        None,
        "the returned host clears the mark"
    );
    let back: Vec<(String, String)> = drain_host_notices(&mut signals)
        .into_iter()
        .filter(|(key, _)| key == "host-back:remoteagent01")
        .collect();
    assert_eq!(back.len(), 1, "one back notice: {back:?}");
    assert!(
        back[0].1.contains("Host node-a is back")
            && back[0].1.contains("remoteagent01")
            && back[0].1.contains("continues"),
        "the back notice names the host and the worker: {}",
        back[0].1
    );
    assert!(
        team.live.lock().await.is_empty(),
        "a remote agent worker holds no Mnemo session"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn revoking_a_host_fails_its_remote_agent_workers() {
    let rig = Rig::start().await;
    let team = rig.team().await;

    let mut revoked = remote_agent_record(team.workspace_root.as_path(), "revokedagent01", &remote_node_id(&team));
    revoked.base_commit = Some("1111111111111111111111111111111111111111".to_string());
    if let Some(remote) = revoked.remote.as_mut() {
        remote.synced_tip = Some("2222222222222222222222222222222222222222".to_string());
    }
    // A finished agent worker of the same host keeps its outcome, and a
    // running one on another host is not touched.
    let mut finished = remote_agent_record(team.workspace_root.as_path(), "finishedagent1", &remote_node_id(&team));
    finished.status = WorkerStatus::Completed;
    let elsewhere = remote_agent_record(team.workspace_root.as_path(), "otherhostagent1", &"e".repeat(32));
    {
        let mut records = team.records.lock().await;
        records.push(revoked);
        records.push(finished);
        records.push(elsewhere);
    }

    let answer = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "revoke", "name": "node-a"}),
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let answer_json: Value = serde_json::from_str(&answer.output).expect("the revoke answer");
    assert_eq!(
        answer_json["failed_workers"],
        serde_json::json!(["revokedagent01"]),
        "{answer_json}"
    );

    let failed = team.worker("revokedagent01").await.expect("the failed record");
    assert_eq!(failed.status, WorkerStatus::Failed);
    assert_eq!(
        failed.error.as_deref(),
        Some("host 'node-a' was revoked; Mnemo can no longer follow worker 'revokedagent01's Claude Code session there. Stop that session (SendMessage it to stop, or end it in the app), then team_resume continues the worker here with host \"local\" from its last synced commit 2222222.")
    );
    assert!(
        failed.remote.is_some(),
        "the record keeps its checkout for team_resume"
    );

    let finished = team.worker("finishedagent1").await.expect("the finished record");
    assert_eq!(finished.status, WorkerStatus::Completed);
    assert!(finished.error.is_none());
    let other = team.worker("otherhostagent1").await.expect("the other record");
    assert_eq!(other.status, WorkerStatus::Working);
    assert!(other.error.is_none());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn pinned_agent_prepare_failure_retry_stays_an_agent() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    // The host takes the worker but its checkout cannot be prepared: the pinned
    // arm fails the worker and keeps none of it.
    let blocked = block_node_checkout(&team, "pinned01").await;
    let mut args = remote_agent_dispatch_args(&plan_id, "pinned01");
    args["host"] = serde_json::json!("node-a");
    let first = team
        .handle_lead_host_tool_from(
            "team_dispatch",
            args.clone(),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!first.success, "the first dispatch fails to prepare: {}", first.output);
    let failed = team.worker("pinned01").await.expect("the failed record");
    assert_eq!(failed.status, WorkerStatus::Failed);
    assert!(failed.claude_agent.is_none(), "the step never started");
    assert!(!failed.brief_sent);
    assert!(failed.remote.is_none());

    // The node is back: the retry takes the agent path again instead of
    // turning the step into a Mnemo session.
    unblock_node_checkout(&blocked).await;
    let retry = team
        .handle_lead_host_tool_from("team_dispatch", args, MessageSender::ExternalLead)
        .await;
    assert!(retry.success, "{}", retry.output);
    let answer_json: Value =
        serde_json::from_str(retry.output.lines().next().expect("the answer's JSON line"))
            .expect("the retry answer JSON");
    let result = &answer_json["result"];
    assert_eq!(result["claude_session"]["target"], "ssh");
    assert_eq!(result["claude_session"]["host"], "studio-ssh");
    assert!(
        result["claude_agent"].is_null(),
        "the retry answers the session block, not a local launch: {answer_json}"
    );
    assert!(retry.output.contains("call team_agent_started"), "{}", retry.output);

    let record = team.worker("pinned01").await.expect("the retried record");
    assert_eq!(
        record.claude_agent.as_deref(),
        Some("opus"),
        "the retry stayed an agent worker"
    );
    assert!(record.launch_token.is_none());
    assert!(record.claude_session.is_none());
    let remote = record.remote.as_ref().expect("the retried node checkout");
    assert_eq!(remote.ssh.as_deref(), Some("studio-ssh"));
    assert!(
        std::path::Path::new(remote.path.as_str()).is_dir(),
        "the retried session works in the node checkout: {}",
        remote.path
    );
    assert!(
        team.live.lock().await.is_empty(),
        "no Mnemo session started for an agent tier"
    );
}

// --- Remote agent workers: follow, finish, continue and hand back (plan
// 5e64ccd5 step 5) ---------------------------------------------------------

/// A rig whose node serves the Claude session watch over its own projects
/// folder, its team with node-a linked to the SSH connection `studio-ssh`, and
/// remote agent workers dispatched there with [`dispatch_remote_session`].
struct RemoteSessionRig {
    team: std::sync::Arc<TeamRuntime>,
    plan_id: String,
    projects: tempfile::TempDir,
    _plans: tempfile::TempDir,
    _rig: Rig,
}

async fn remote_session_rig() -> RemoteSessionRig {
    use super::claude_node::{ClaudeNodeExtension, MnemoNodeExtension};

    let projects = tempfile::tempdir().expect("the node's projects folder");
    let extension = std::sync::Arc::new(MnemoNodeExtension {
        claude: ClaudeNodeExtension::with_projects_root(projects.path().to_path_buf()),
    });
    let rig = Rig::start_with_extension(extension).await;
    let (team, plan_id, plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);
    RemoteSessionRig {
        team,
        plan_id,
        projects,
        _plans: plans,
        _rig: rig,
    }
}

/// Dispatch one agent-tier worker onto node-a; returns its record.
async fn dispatch_remote_session(fixture: &RemoteSessionRig, worker_id: &str) -> WorkerRecord {
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_dispatch",
            remote_agent_dispatch_args(&fixture.plan_id, worker_id),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let record = fixture.team.worker(worker_id).await.expect("the worker record");
    assert!(record.remote.is_some(), "the worker runs on the host");
    assert!(record.claude_agent.is_some(), "the worker runs as a Claude Code agent");
    record
}

/// The node transcript of `session` for `worker`, in the projects folder
/// Claude Code names after the worker's node checkout.
fn remote_session_path(fixture: &RemoteSessionRig, worker: &WorkerRecord, session: &str) -> std::path::PathBuf {
    let checkout = &worker.remote.as_ref().expect("a remote worker").path;
    let slug: String = checkout
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let folder = fixture.projects.path().join(slug);
    std::fs::create_dir_all(&folder).expect("the session folder");
    folder.join(format!("{session}.jsonl"))
}

/// The session's prompt record: the marker the node finds the worker by.
fn remote_prompt_record(worker: &WorkerRecord) -> String {
    json!({"type": "user", "message": {"role": "user", "content": format!(
        "Mnemo worker {} on branch {}: this Claude Code session runs on host node-a; Mnemo follows its transcript.\n\nDo the step.",
        worker.id, worker.branch
    )}})
    .to_string()
}

fn remote_text_record(text: &str) -> String {
    json!({"type": "assistant", "message": {
        "role": "assistant",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
    }})
    .to_string()
}

fn remote_tool_record() -> String {
    json!({"type": "assistant", "message": {
        "role": "assistant",
        "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {}}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 40, "output_tokens": 2},
    }})
    .to_string()
}

fn remote_user_record(text: &str) -> String {
    json!({"type": "user", "message": {"role": "user", "content": text}}).to_string()
}

/// Write `lines` as a whole transcript.
fn write_remote_session(path: &std::path::Path, lines: &[String]) {
    let mut body = lines.join("\n");
    body.push('\n');
    std::fs::write(path, body).expect("the session transcript");
}

/// Back-date a transcript's last write by `by`.
fn age_remote_session(path: &std::path::Path, by: std::time::Duration) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open the transcript")
        .set_modified(std::time::SystemTime::now() - by)
        .expect("set the transcript's time");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn remote_agent_session_is_discovered_and_registered() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let worker = dispatch_remote_session(&fixture, "rwatch01").await;
    // Dispatched a while ago: an older session of the worker is still its.
    team.update_worker("rwatch01", |record| {
        record.created_at_ms = record.created_at_ms.saturating_sub(60_000)
    })
    .await;
    let older = remote_session_path(&fixture, &worker, "session-older");
    write_remote_session(&older, &[remote_prompt_record(&worker), remote_tool_record()]);
    age_remote_session(&older, std::time::Duration::from_secs(10));
    let newer = remote_session_path(&fixture, &worker, "session-newer");
    write_remote_session(&newer, &[remote_prompt_record(&worker), remote_tool_record()]);
    let mut notices = team.subscribe_board();

    team.watch_agents_now().await;

    let record = team.worker("rwatch01").await.expect("the worker");
    assert_eq!(record.claude_agent_id.as_deref(), Some("session-newer"));
    assert!(
        record
            .claude_agent_transcript
            .as_deref()
            .is_some_and(|path| path.ends_with("session-newer.jsonl")),
        "the host's transcript path is recorded: {:?}",
        record.claude_agent_transcript
    );
    assert_eq!(record.status, WorkerStatus::Working);
    assert!(record.claude_session.is_none(), "the lead has not reported a session");
    let sent = count_notices(&mut notices, "More than one Claude Code session");
    assert_eq!(
        sent,
        vec!["worker_id=rwatch01\nMore than one Claude Code session on host node-a names rwatch01; Mnemo follows the newest.".to_string()]
    );
    let agent = status_agent(team, "rwatch01").await;
    assert_eq!(agent["id"], "session-newer");
    assert_eq!(agent["tool_calls"], 1);
    assert_eq!(agent["tokens"], 42);
    assert_eq!(agent["finished"], false);

    // A later pass names the session: no second notice.
    team.watch_agents_now().await;
    assert!(count_notices(&mut notices, "More than one Claude Code session").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn remote_agent_turn_end_finishes_with_last_text() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let worker = dispatch_remote_session(&fixture, "rfinish01").await;
    let path = remote_session_path(&fixture, &worker, "session-done");
    write_remote_session(
        &path,
        &[
            remote_prompt_record(&worker),
            remote_tool_record(),
            remote_text_record("Done on the host: commit abc123."),
        ],
    );
    team.drain_external_notices();

    team.watch_agents_now().await;

    let record = team.worker("rfinish01").await.expect("the worker");
    assert_eq!(record.status, WorkerStatus::Completed);
    assert_eq!(record.report.as_deref(), Some("Done on the host: commit abc123."));
    assert_eq!(record.turns, 1);
    let notices = team.drain_external_notices();
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("Done on the host: commit abc123.")),
        "the finished notice quotes the session's last text: {notices:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn remote_agent_stall_notice_after_silence() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let worker = dispatch_remote_session(&fixture, "rstall01").await;
    // The session's last word is a tool call: it never counts as ended, so
    // silence is a stall (the pinned clock is the back-dated transcript).
    let path = remote_session_path(&fixture, &worker, "session-stall");
    write_remote_session(&path, &[remote_prompt_record(&worker), remote_tool_record()]);
    let mut notices = team.subscribe_board();
    team.watch_agents_now().await;
    assert!(count_notices(&mut notices, "has written nothing").is_empty());
    assert_eq!(status_agent(team, "rstall01").await["stalled"], false);

    age_remote_session(&path, std::time::Duration::from_secs(11 * 60));
    team.watch_agents_now().await;
    team.watch_agents_now().await;
    let sent = count_notices(&mut notices, "has written nothing");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].contains("rstall01's Claude Code agent has written nothing for 11 minutes"),
        "{}",
        sent[0]
    );
    assert_eq!(status_agent(team, "rstall01").await["stalled"], true);

    // A host that is away is offline, not silent.
    team.update_worker("rstall01", |record| {
        if let Some(remote) = record.remote.as_mut() {
            remote.offline_since_ms = Some(unix_ms());
        }
    })
    .await;
    assert_eq!(status_agent(team, "rstall01").await["stalled"], false);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn remote_agent_continue_block_names_session() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    dispatch_remote_session(&fixture, "rcontinue01").await;

    // Before the lead reports the session, the block names the session name
    // its start used.
    let answer = team
        .handle_lead_host_tool_from(
            "team_message",
            json!({"worker_id": "rcontinue01", "text": "Also cover the edge case."}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let block = &answer.data.as_ref().expect("the answer data")["continue_session"];
    assert_eq!(block["session"], "mnemo-rcontinue01");
    assert_eq!(block["host"], "studio-ssh");
    assert_eq!(block["message"], "Also cover the edge case.");

    let started = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rcontinue01", "agent_id": "local_sess42"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(started.success, "{}", started.output);
    let answer = team
        .handle_lead_host_tool_from(
            "team_message",
            json!({"worker_id": "rcontinue01", "text": "Run the tests again."}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let data = answer.data.as_ref().expect("the answer data");
    assert!(data["continue_agent"].is_null(), "no local continue block: {data}");
    let block = &data["continue_session"];
    assert_eq!(block["session"], "local_sess42");
    assert_eq!(block["host"], "studio-ssh");
    assert_eq!(block["message"], "Run the tests again.");
    let result: Value =
        serde_json::from_str(answer.output.lines().next().expect("the JSON line")).expect("json");
    assert_eq!(result["result"]["continue_session"], *block);
    assert!(
        answer.output.contains("Continue rcontinue01's Claude Code session on host node-a with SendMessage to local_sess42, sending the message below; Mnemo finishes the worker when the session ends its turn."),
        "{}",
        answer.output
    );
    assert!(!answer.output.contains("launch token"), "{}", answer.output);
    let record = team.worker("rcontinue01").await.expect("the worker");
    assert!(record.launch_token.is_none(), "a remote session never gets a launch token");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn remote_agent_team_agent_started_records_session_handle() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let worker = dispatch_remote_session(&fixture, "rstarted01").await;

    let bad = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rstarted01", "agent_id": "not a session!"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!bad.success);
    assert!(bad.output.contains("team_agent_started requires the agent's id"), "{}", bad.output);

    let started = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rstarted01", "agent_id": "sess-a"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(started.success, "{}", started.output);
    assert_eq!(
        started.output,
        "Registered Claude Code session sess-a for rstarted01; Mnemo follows its transcript on host node-a."
    );
    let record = team.worker("rstarted01").await.expect("the worker");
    assert_eq!(record.claude_session.as_deref(), Some("sess-a"));
    assert!(record.claude_agent_id.is_none(), "the watcher finds the transcript");
    assert!(record.claude_agent_transcript.is_none());

    // The watcher finds the session's transcript on the host.
    let path = remote_session_path(&fixture, &worker, "transcript-a");
    write_remote_session(&path, &[remote_prompt_record(&worker), remote_tool_record()]);
    team.watch_agents_now().await;
    let record = team.worker("rstarted01").await.expect("the worker");
    assert_eq!(record.claude_agent_id.as_deref(), Some("transcript-a"));
    assert_eq!(record.claude_session.as_deref(), Some("sess-a"));

    // The same session again changes nothing.
    let again = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rstarted01", "agent_id": "sess-a"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(again.success, "{}", again.output);
    assert_eq!(
        team.worker("rstarted01").await.expect("the worker").claude_agent_id.as_deref(),
        Some("transcript-a")
    );

    // Another session starts the following over.
    let other = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rstarted01", "agent_id": "sess-b"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(other.success, "{}", other.output);
    let record = team.worker("rstarted01").await.expect("the worker");
    assert_eq!(record.claude_session.as_deref(), Some("sess-b"));
    assert!(record.claude_agent_id.is_none());
    assert!(record.claude_agent_transcript.is_none());
    assert!(team.agent_watch.remote_seen("rstarted01").is_none());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn remote_agent_continue_does_not_finish_on_the_old_turn_end() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let worker = dispatch_remote_session(&fixture, "rturnid01").await;
    let path = remote_session_path(&fixture, &worker, "session-turns");
    let mut lines = vec![remote_prompt_record(&worker), remote_text_record("First run done.")];
    write_remote_session(&path, &lines);
    team.watch_agents_now().await;
    let record = team.worker("rturnid01").await.expect("the worker");
    assert_eq!(record.status, WorkerStatus::Completed);
    assert_eq!(record.report.as_deref(), Some("First run done."));

    // The lead continues the session; the host still reports the old turn end
    // until the lead's message lands.
    let answer = team
        .handle_lead_host_tool_from(
            "team_message",
            json!({"worker_id": "rturnid01", "text": "Fix the review finding."}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    assert_eq!(
        team.worker("rturnid01").await.expect("the worker").status,
        WorkerStatus::Working
    );
    team.watch_agents_now().await;
    let record = team.worker("rturnid01").await.expect("the worker");
    assert_eq!(
        record.status,
        WorkerStatus::Working,
        "the previous turn's end is not this run's"
    );
    assert_eq!(record.turns, 1);

    // The continued turn ends.
    lines.push(remote_user_record("Fix the review finding."));
    lines.push(remote_text_record("Second run done."));
    write_remote_session(&path, &lines);
    team.watch_agents_now().await;
    let record = team.worker("rturnid01").await.expect("the worker");
    assert_eq!(record.status, WorkerStatus::Completed);
    assert_eq!(record.report.as_deref(), Some("Second run done."));
    assert_eq!(record.turns, 2);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn remote_agent_hand_back_checks_node_dirty() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let never = dispatch_remote_session(&fixture, "rhandone").await;
    dispatch_remote_session(&fixture, "rhandtwo").await;
    // rhand02's session was started and reported, but not found yet.
    let started = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rhandtwo", "agent_id": "sess-running"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(started.success, "{}", started.output);
    // The node checkout holds uncommitted work; the hub's shadow does not.
    let node_checkout = std::path::PathBuf::from(&never.remote.as_ref().expect("remote").path);
    std::fs::write(node_checkout.join("left-behind.txt"), "uncommitted\n").expect("write");
    assert!(team.worker_checkout_dirty(&never).await);
    assert!(!super::agent_watch::checkout_dirty(&CliGit, &never.worktree).await, "the shadow is clean");

    set_hand_back_grace(team, 0);
    assert!(team.detach_external_lead());
    // Before the host answered, nothing goes back.
    assert!(team.hand_back_agent_workers().await.expect("no error").is_empty());

    team.watch_agents_now().await;

    let handed = team.worker("rhandone").await.expect("the worker");
    assert_eq!(handed.status, WorkerStatus::Interrupted);
    assert!(handed.claude_agent.is_none());
    assert!(handed.remote.is_some(), "the record still names its host");
    let notices = handed_back_notices(team, "rhandone");
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("has uncommitted changes"), "{}", notices[0]);
    let named = format!("Its checkout {} on host node-a has", node_checkout.display());
    assert!(notices[0].contains(&named), "{}", notices[0]);

    let kept = team.worker("rhandtwo").await.expect("the worker");
    assert_eq!(kept.status, WorkerStatus::Working, "a reported session may be writing");
    assert_eq!(kept.claude_agent.as_deref(), Some("opus"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn remote_agent_resume_local_gives_claude_agent_block() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    dispatch_remote_session(&fixture, "rlocal01").await;
    dispatch_remote_session(&fixture, "rlocal02").await;

    // A registered session may still write the node checkout.
    let started = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rlocal02", "agent_id": "sess-busy"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(started.success, "{}", started.output);
    let refused = team
        .handle_lead_host_tool_from(
            "team_resume",
            json!({"worker_id": "rlocal02", "host": "local"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!refused.success);
    assert_eq!(
        refused.output,
        "worker 'rlocal02' has a Claude Code session on host 'node-a'; stop it, mark the run with team_agent_done, then resume with host \"local\"."
    );

    // A tier with host "local" is refused: the move keeps the worker as it is.
    let refused = team
        .handle_lead_host_tool_from(
            "team_resume",
            json!({"worker_id": "rlocal01", "host": "local", "tier": "high"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!refused.success);
    assert_eq!(
        refused.output,
        "team_resume with host \"local\" moves the worker here unchanged; resume it here first, then change its tier."
    );
    assert!(team.worker("rlocal01").await.expect("the worker").remote.is_some());

    let moved = team
        .handle_lead_host_tool_from(
            "team_resume",
            json!({"worker_id": "rlocal01", "host": "local"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(moved.success, "{}", moved.output);
    let record = team.worker("rlocal01").await.expect("the worker");
    assert!(record.remote.is_none(), "the worker runs here now");
    assert_eq!(record.status, WorkerStatus::Working);
    assert_eq!(record.claude_agent.as_deref(), Some("opus"));
    let token = record.launch_token.clone().expect("a fresh launch token");
    let block = &moved.data.as_ref().expect("the answer data")["claude_agent"];
    assert_eq!(block["isolation"], "worktree");
    assert_eq!(block["branch"], record.branch);
    let prompt = block["prompt"].as_str().expect("the prompt");
    assert!(prompt.starts_with("Mnemo launch token: "), "{prompt}");
    assert!(prompt.contains(&token), "{prompt}");
    assert!(super::agent_watch::waits_for_local_agent(&record));
}

/// Put a worker on the rig's node and into `team.records` without a window
/// in which the node checkout exists but no record references it.
///
/// The team's host monitor (`attach_hosts` runs `reconcile_hosts` at once and
/// again on every link change) releases a `wt/agent-*` checkout that no live
/// record references, deleting its branch. Two guards close that window the
/// way a real dispatch does: the branch is reserved on the team's remote seam
/// (the reconciler skips a reserved branch, checked after it lists the node's
/// checkouts), and the records lock is held across the node preparation so a
/// pass parks at its records read until the record is in place; `shape` edits
/// the record while the lock is held.
async fn stage_worker_on_node(
    rig: &Rig,
    team: &TeamRuntime,
    id: &str,
    commit: bool,
    shape: impl FnOnce(&mut WorkerRecord, &RemoteCheckout, &str),
) -> (RemoteCheckout, String) {
    let branch = format!("wt/agent-{id}");
    let node_id = remote_node_id(team);
    team.remote.reserve(&node_id, &branch);
    let mut records = team.records.lock().await;
    let (mut record, remote, tip) = rig.worker_on_node(id, commit).await;
    shape(&mut record, &remote, &tip);
    records.push(record);
    drop(records);
    team.remote.release_reservation(&node_id, &branch);
    (remote, tip)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn remote_handoff_without_ssh_link_is_refused() {
    let rig = Rig::start().await;
    let (team, _plan_id, _plans) = remote_agent_team(&rig).await;
    stage_worker_on_node(&rig, &team, "rhandoff01", false, |record, _remote, _tip| {
        record.status = WorkerStatus::Interrupted;
        record.model = Some("test/scripted-average".into());
        record.tier = Some("medium".into());
    })
    .await;
    team.persist().await.expect("persist the remote worker");

    let refused = {
        let _guard = team.merge_lock.lock().await;
        team.hand_to_agent_locked("rhandoff01", "high", ChangeSource::Lead)
            .await
            .err()
            .expect("the hand-off is refused")
    };
    assert_eq!(
        refused,
        "host 'node-a' has no SSH connection linked; team_resume with host \"local\" first or link the host with team_hosts"
    );
    let record = team.worker("rhandoff01").await.expect("the worker");
    assert!(record.claude_agent.is_none(), "nothing changed");
    assert!(record.launch_token.is_none());
    assert_eq!(record.status, WorkerStatus::Interrupted);
    assert!(record.remote.as_ref().is_some_and(|remote| remote.ssh.is_none()));
    let blocked = team.agent_handoff_blocked(&record).await;
    assert_eq!(blocked.as_deref(), Some(refused.as_str()), "escalation folds onto a model");

    // Linked, the hand-off answers the session block with the host's
    // connection and no launch token.
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);
    let handed = {
        let _guard = team.merge_lock.lock().await;
        team.hand_to_agent_locked("rhandoff01", "high", ChangeSource::Lead)
            .await
            .expect("no error")
            .expect("a hand-off")
    };
    assert!(handed.claude_agent.is_none());
    let block = handed.claude_session.as_ref().expect("the session block");
    assert_eq!(block["host"], "studio-ssh");
    let prompt = block["prompt"].as_str().expect("the prompt");
    assert!(prompt.starts_with("Mnemo worker rhandoff01 on branch "), "{prompt}");
    assert!(prompt.contains("already worked on this step in this checkout"), "{prompt}");
    let record = team.worker("rhandoff01").await.expect("the worker");
    assert_eq!(record.claude_agent.as_deref(), Some("opus"));
    assert!(record.launch_token.is_none());
    assert_eq!(
        record.remote.as_ref().and_then(|remote| remote.ssh.as_deref()),
        Some("studio-ssh")
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn agent_refusal_retry_hint_covers_both_refusals() {
    let rig = Rig::start().await;
    let team = rig.team().await;
    let scratch = tempfile::tempdir().expect("scratch");
    let mut waiting = worker(scratch.path(), "hintwait01");
    waiting.claude_agent = Some("opus".into());
    waiting.status = WorkerStatus::Working;
    team.records.lock().await.push(waiting);
    let waiting_refusal = team
        .agent_launch_refusal_for(None, false)
        .await
        .expect("the waiting worker refuses a local launch");
    assert_eq!(
        super::agent_watch::agent_refusal_retry_hint(&waiting_refusal),
        "retry with the same worker ID once the waiting worker is launched"
    );
    for index in 0..super::agent_watch::AGENT_WORKER_CAP {
        let mut running = worker(scratch.path(), &format!("hintrun{index:02}"));
        running.claude_agent = Some("opus".into());
        running.claude_agent_id = Some(format!("agent-{index}"));
        running.status = WorkerStatus::Working;
        team.records.lock().await.push(running);
    }
    // A remote start skips the waiting check: the cap refuses it.
    let cap_refusal = team
        .agent_launch_refusal_for(None, true)
        .await
        .expect("the cap refuses");
    assert_eq!(
        super::agent_watch::agent_refusal_retry_hint(&cap_refusal),
        "retry with the same worker ID when an agent worker finishes"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn handoff_after_unlink_is_refused() {
    let rig = Rig::start().await;
    let (team, _plan_id, _plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);
    // The checkout still carries the connection it was placed with.
    stage_worker_on_node(&rig, &team, "unlinkho1", false, |record, _remote, _tip| {
        record.status = WorkerStatus::Interrupted;
        record.model = Some("test/scripted-average".into());
        record.tier = Some("medium".into());
        if let Some(remote) = record.remote.as_mut() {
            remote.ssh = Some("studio-ssh".into());
        }
    })
    .await;
    team.persist().await.expect("persist the remote worker");
    // The user withdraws the approval.
    let unlinked = team
        .handle_lead_host_tool("team_hosts", json!({"action": "unlink", "name": "node-a"}))
        .await;
    assert!(unlinked.success, "{}", unlinked.output);

    let refused = {
        let _guard = team.merge_lock.lock().await;
        team.hand_to_agent_locked("unlinkho1", "high", ChangeSource::Lead)
            .await
            .err()
            .expect("the hand-off is refused")
    };
    assert_eq!(
        refused,
        "host 'node-a' has no SSH connection linked; team_resume with host \"local\" first or link the host with team_hosts"
    );
    let record = team.worker("unlinkho1").await.expect("the worker");
    assert!(record.claude_agent.is_none(), "nothing changed");
    assert!(record.launch_token.is_none());
    assert_eq!(record.status, WorkerStatus::Interrupted);
    assert!(team.agent_handoff_blocked(&record).await.is_some());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn reused_dispatch_after_unlink_gives_no_session_block() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    dispatch_remote_session(&fixture, "reuseunl1").await;
    let unlinked = team
        .handle_lead_host_tool("team_hosts", json!({"action": "unlink", "name": "node-a"}))
        .await;
    assert!(unlinked.success, "{}", unlinked.output);

    let again = team
        .handle_lead_host_tool_from(
            "team_dispatch",
            remote_agent_dispatch_args(&fixture.plan_id, "reuseunl1"),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(again.success, "{}", again.output);
    let answer: Value =
        serde_json::from_str(again.output.lines().next().expect("the JSON line")).expect("json");
    assert_eq!(answer["result"]["reused"], true, "{answer}");
    assert!(answer["result"].get("claude_session").is_none(), "{answer}");
    assert!(answer["result"]["claude_agent"].is_null(), "{answer}");
    let data = again.data.as_ref().expect("the answer data");
    assert!(data.get("claude_session").is_none(), "{data}");
    assert!(!again.output.contains("call start_session"), "{}", again.output);
    assert!(
        again.output.contains("host 'node-a' is no longer linked to an SSH connection; team_resume with host \"local\" moves the worker here, or link the host again"),
        "{}",
        again.output
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn relocate_local_refuses_while_another_local_agent_waits() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    dispatch_remote_session(&fixture, "relocwt01").await;
    // A local agent worker waits for its launch: the one WorktreeCreate hook
    // could not tell two waiting checkouts apart.
    let scratch = tempfile::tempdir().expect("scratch");
    let mut waiting = worker(scratch.path(), "waitlocal1");
    waiting.claude_agent = Some("opus".into());
    waiting.status = WorkerStatus::Working;
    team.records.lock().await.push(waiting);
    let expected = team
        .agent_launch_refusal_for(Some("relocwt01"), false)
        .await
        .expect("the waiting worker refuses a local launch");

    let refused = team
        .handle_lead_host_tool_from(
            "team_resume",
            json!({"worker_id": "relocwt01", "host": "local"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!refused.success);
    assert_eq!(refused.output, expected);
    let record = team.worker("relocwt01").await.expect("the worker");
    assert!(record.remote.is_some(), "the worker stays on its host");
    assert!(record.launch_token.is_none());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn reused_dispatch_after_relink_names_the_live_connection() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    dispatch_remote_session(&fixture, "relinkre1").await;
    // The user moves the approval from studio-ssh to another connection.
    let unlinked = team
        .handle_lead_host_tool("team_hosts", json!({"action": "unlink", "name": "node-a"}))
        .await;
    assert!(unlinked.success, "{}", unlinked.output);
    let relinked = team
        .handle_lead_host_tool(
            "team_hosts",
            json!({"action": "link", "name": "node-a", "ssh": "office-ssh"}),
        )
        .await;
    assert!(relinked.success, "{}", relinked.output);

    let again = team
        .handle_lead_host_tool_from(
            "team_dispatch",
            remote_agent_dispatch_args(&fixture.plan_id, "relinkre1"),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(again.success, "{}", again.output);
    let answer: Value =
        serde_json::from_str(again.output.lines().next().expect("the JSON line")).expect("json");
    assert_eq!(answer["result"]["reused"], true, "{answer}");
    assert_eq!(answer["result"]["claude_session"]["host"], "office-ssh", "{answer}");
    let data = again.data.as_ref().expect("the answer data");
    assert_eq!(data["claude_session"]["host"], "office-ssh", "{data}");
    assert!(
        again.output.contains("over SSH connection 'office-ssh'"),
        "{}",
        again.output
    );
    assert!(!again.output.contains("studio-ssh"), "{}", again.output);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn reconcile_releases_a_merged_remote_workers_checkout() {
    let rig = Rig::start().await;
    let team = rig.team().await;
    // The worker merged: its local worktree is gone, its `remote` record stays
    // for history and display. Its node checkout must be released so the next
    // dispatch can use that pool.
    let (remote, _tip) = stage_worker_on_node(&rig, &team, "releasem1", true, |record, _, _| {
        record.status = WorkerStatus::Merged;
        record.worktree = std::path::PathBuf::new();
    })
    .await;
    team.persist().await.expect("persist the merged remote worker");

    team.reconcile_hosts().await;

    let listed: mnemo::remote::repo::CheckoutListAnswer = serde_json::from_value(
        rig.call_node(
            &remote,
            mnemo::remote::repo::CHECKOUT_LIST,
            json!(mnemo::remote::repo::CheckoutList {
                project: remote.project.clone(),
            }),
            std::time::Duration::from_secs(30),
        )
        .await
        .expect("the node lists its checkouts"),
    )
    .expect("checkout.list is JSON");
    let info = listed
        .checkouts
        .into_iter()
        .find(|info| info.checkout == remote.checkout)
        .expect("the released checkout is still listed");
    assert!(
        info.branch.is_none(),
        "the merged worker's checkout is detached: {info:?}"
    );
    let record = team.worker("releasem1").await.expect("the worker");
    assert_eq!(record.status, WorkerStatus::Merged);
    assert!(
        record.remote.is_some(),
        "the remote record stays for history and display"
    );
}

/// A reconcile pass that read the records before a dispatch prepared its node
/// checkout, and listed the node after the dispatch stored the record and
/// dropped its reservation, must not take the fresh checkout for an orphan:
/// the live worker keeps its branch, and a later bundle of it succeeds.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_live_remote_workers_branch_survives_reconcile_and_releases() {
    let rig = Rig::start().await;
    let team = rig.team().await;
    let node_id = remote_node_id(&team);
    let host = team.remote.host("node-a").expect("the paired host");

    // The dispatch's record exists before its node checkout, as in a real
    // dispatch: a live shadow worktree, no `remote` yet.
    let id = "livebr01";
    let branch = format!("wt/agent-{id}");
    let root = team.workspace_root.clone();
    let base = phase3::git_value(&root, &["rev-parse", "HEAD"])
        .await
        .expect("base commit");
    let shadow = root.join(".worktrees").join(format!("agent-{id}"));
    run_git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            shadow.to_str().expect("utf-8 path"),
            "-b",
            &branch,
            &base,
        ],
    );
    let mut record = worker(&root, id);
    record.branch = branch.clone();
    record.worktree = shadow;
    record.base_commit = Some(base.clone());
    record.status = WorkerStatus::Working;
    team.records.lock().await.push(record.clone());

    // Hold one reconcile pass just before it lists the node's checkouts.
    let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
    let (proceed_tx, proceed_rx) = tokio::sync::oneshot::channel();
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel::<()>();
    team.remote
        .set_reconcile_gate(super::remote::ReconcileGate {
            reached: reached_tx,
            proceed: proceed_rx,
            finished: finished_tx,
        });
    let pass = {
        let team = team.clone();
        tokio::spawn(async move { team.reconcile_hosts().await })
    };
    reached_rx.await.expect("a reconcile pass reaches the checkout list");

    // The dispatch prepares the node checkout, stores the record, drops the
    // reservation, and the worker commits on the node.
    let choice = super::placement::NodeChoice {
        node_id: node_id.clone(),
        name: host.name.clone(),
        os: host.os.clone(),
        pinned: true,
        ssh: None,
    };
    team.prepare_remote_checkout(&mut record, &choice, &base, false, None)
        .await
        .expect("prepare the node checkout");
    assert!(!team.remote.is_reserved(&node_id, &branch));
    let remote = record.remote.clone().expect("the record names its checkout");
    let node_checkout = std::path::PathBuf::from(&remote.path);
    std::fs::write(node_checkout.join("work.txt"), "remote work\n").expect("write");
    for args in [
        &["config", "user.name", "Mnemo2 Test"][..],
        &["config", "user.email", "mnemo2@example.invalid"][..],
        &["add", "-A"][..],
        &["commit", "-q", "-m", "remote work"][..],
    ] {
        run_git(&node_checkout, args);
    }
    let tip = phase3::git_value(&node_checkout, &["rev-parse", "HEAD"])
        .await
        .expect("the node tip");

    // The held pass lists the node and finishes.
    proceed_tx.send(()).expect("the held pass waits");
    let _ = finished_rx.await;
    pass.await.expect("the reconcile pass");

    let listed: mnemo::remote::repo::CheckoutListAnswer = serde_json::from_value(
        rig.call_node(
            &remote,
            mnemo::remote::repo::CHECKOUT_LIST,
            json!(mnemo::remote::repo::CheckoutList {
                project: remote.project.clone(),
            }),
            std::time::Duration::from_secs(30),
        )
        .await
        .expect("the node lists its checkouts"),
    )
    .expect("checkout.list is JSON");
    let info = listed
        .checkouts
        .into_iter()
        .find(|info| info.checkout == remote.checkout)
        .expect("the worker's checkout is listed");
    assert_eq!(
        info.branch.as_deref(),
        Some(branch.as_str()),
        "the live worker's checkout keeps its branch: {info:?}"
    );
    assert_eq!(info.tip, tip, "the worker's commit stays on its branch");
    let synced = team
        .sync_remote(id)
        .await
        .expect("the hub bundles the live worker's branch from the node");
    assert_eq!(synced.tip, tip);
}

/// A pair answer with the fields that change on every call removed.
fn without_pairing_noise(mut value: Value) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.remove("code");
        object.remove("expires_in_s");
        object.remove("commands");
    }
    value
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn hosts_action_matches_the_team_hosts_tool_output() {
    let rig = Rig::start().await;
    let (team, _plan_id, _plans) = remote_agent_team(&rig).await;

    let tool = team
        .handle_lead_host_tool("team_hosts", json!({"action": "list"}))
        .await;
    assert!(tool.success, "{}", tool.output);
    let tool: Value = serde_json::from_str(&tool.output).expect("list JSON");
    let action = team
        .hosts_action("list", None, None)
        .await
        .expect("the list action");
    // The catalog finishes syncing between the two calls, so it may differ.
    let steady = |mut value: Value| {
        if let Some(hosts) = value["hosts"].as_array_mut() {
            for host in hosts {
                host["catalog_ready"] = Value::Null;
            }
        }
        value
    };
    assert_eq!(steady(tool), steady(action.clone()));
    assert_eq!(action["action"], "team_hosts");
    assert_eq!(action["hosts"][0]["name"], "node-a");

    let tool = team
        .handle_lead_host_tool("team_hosts", json!({"action": "pair", "name": "studio"}))
        .await;
    assert!(tool.success, "{}", tool.output);
    let tool: Value = serde_json::from_str(&tool.output).expect("pair JSON");
    let action = team
        .hosts_action("pair", Some("studio"), None)
        .await
        .expect("the pair action");
    assert_eq!(
        without_pairing_noise(tool.clone()),
        without_pairing_noise(action.clone())
    );
    assert!(action["code"].as_str().is_some_and(|code| !code.is_empty()));
    assert!(action["expires_in_s"].as_u64().is_some());
    assert_eq!(action["commands"].as_array().map(Vec::len), Some(2));
    assert_eq!(tool["hub"], action["hub"]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn hosts_action_link_unlink_round_trip() {
    let rig = Rig::start().await;
    let (team, _plan_id, _plans) = remote_agent_team(&rig).await;

    let linked = team
        .hosts_action("link", Some("node-a"), Some("studio-ssh"))
        .await
        .expect("link");
    assert_eq!(linked["linked"]["ssh"], "studio-ssh");
    let listed = team.hosts_action("list", None, None).await.expect("list");
    assert_eq!(listed["hosts"][0]["ssh"], "studio-ssh");

    let unlinked = team
        .hosts_action("unlink", Some("node-a"), None)
        .await
        .expect("unlink");
    assert_eq!(unlinked["unlinked"]["name"], "node-a");
    assert_eq!(unlinked["unlinked"]["ssh"], Value::Null);
    let listed = team.hosts_action("list", None, None).await.expect("list");
    assert_eq!(listed["hosts"][0]["ssh"], Value::Null);

    // A bad ssh gives the tool's own error text.
    let tool = team
        .handle_lead_host_tool(
            "team_hosts",
            json!({"action": "link", "name": "node-a", "ssh": "  "}),
        )
        .await;
    assert!(!tool.success);
    let error = team
        .hosts_action("link", Some("node-a"), Some("  "))
        .await
        .expect_err("a blank ssh is refused");
    assert_eq!(error, tool.output);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn hosts_action_unknown_action_errors() {
    let rig = Rig::start().await;
    let (team, _plan_id, _plans) = remote_agent_team(&rig).await;
    let error = team
        .hosts_action("explode", None, None)
        .await
        .expect_err("an unknown action");
    assert_eq!(
        error,
        "team_hosts requires 'action' to be list, pair, revoke, link, or unlink"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn continue_after_relink_names_the_live_connection() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let placed = dispatch_remote_session(&fixture, "rrelink01").await;
    assert_eq!(
        placed.remote.as_ref().and_then(|remote| remote.ssh.as_deref()),
        Some("studio-ssh"),
        "the record stores the connection its host was placed with"
    );
    // The user withdraws the approval from studio-ssh and gives it to another
    // connection: the continue answer must name the live one.
    let unlinked = team
        .handle_lead_host_tool("team_hosts", json!({"action": "unlink", "name": "node-a"}))
        .await;
    assert!(unlinked.success, "{}", unlinked.output);
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            json!({"action": "link", "name": "node-a", "ssh": "office-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    let answer = team
        .handle_lead_host_tool_from(
            "team_message",
            json!({"worker_id": "rrelink01", "text": "Also cover the edge case."}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let result: Value =
        serde_json::from_str(answer.output.lines().next().expect("the JSON line")).expect("json");
    assert_eq!(
        result["result"]["continue_session"]["host"], "office-ssh",
        "{result}"
    );
    let data = answer.data.as_ref().expect("the answer data");
    assert_eq!(data["continue_session"]["host"], "office-ssh", "{data}");
    assert!(!answer.output.contains("studio-ssh"), "{}", answer.output);
    assert!(
        !data.to_string().contains("studio-ssh"),
        "the answer never names the withdrawn connection: {data}"
    );

    // Only the answer changed: the stored record still names the connection
    // the worker was placed with.
    let stored = team.worker("rrelink01").await.expect("the worker");
    assert_eq!(
        stored.remote.as_ref().and_then(|remote| remote.ssh.as_deref()),
        Some("studio-ssh")
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn continue_after_unlink_explains_the_missing_link() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    dispatch_remote_session(&fixture, "runlinkc1").await;
    let unlinked = team
        .handle_lead_host_tool("team_hosts", json!({"action": "unlink", "name": "node-a"}))
        .await;
    assert!(unlinked.success, "{}", unlinked.output);

    let answer = team
        .handle_lead_host_tool_from(
            "team_message",
            json!({"worker_id": "runlinkc1", "text": "Also cover the edge case."}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let result: Value =
        serde_json::from_str(answer.output.lines().next().expect("the JSON line")).expect("json");
    assert!(
        result["result"]["continue_session"]["host"].is_null(),
        "{result}"
    );
    let data = answer.data.as_ref().expect("the answer data");
    assert!(data["continue_session"]["host"].is_null(), "{data}");
    assert_eq!(data["continue_session"]["session"], "mnemo-runlinkc1", "{data}");
    let explanation = super::control::unlinked_session_text("node-a");
    assert!(answer.output.contains(&explanation), "{}", answer.output);

    // The stored record keeps the connection its host was placed with.
    let stored = team.worker("runlinkc1").await.expect("the worker");
    assert_eq!(
        stored.remote.as_ref().and_then(|remote| remote.ssh.as_deref()),
        Some("studio-ssh")
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn merged_remote_worker_has_no_offline_mark() {
    let rig = Rig::start().await;
    let team = rig.team().await;
    // The node link went down while the worker ran: its record carries the
    // away mark the host monitor set.
    stage_worker_on_node(&rig, &team, "mergedrm01", true, |record, remote, tip| {
        record.status = WorkerStatus::InReview;
        record.checks = vec![WorkerCheck {
            name: "cargo test --workspace".into(),
            status: "passed".into(),
            detail: None,
            tip: tip.to_string(),
        }];
        record.review = Some(ReviewRecord {
            summary: "reviewed".into(),
            tip: tip.to_string(),
            reviewed_at_ms: 1,
            evidence: Some(evidence()),
            lane: None,
        });
        assert!(remote.offline_since_ms.is_none());
        if let Some(remote) = record.remote.as_mut() {
            remote.offline_since_ms = Some(phase3::now_ms() as u64 - 30_000);
        }
    })
    .await;
    team.persist().await.expect("persist the remote worker");
    let staged = team.worker("mergedrm01").await.expect("the staged worker");
    assert!(
        staged
            .remote
            .as_ref()
            .and_then(|remote| remote.offline_since_ms)
            .is_some(),
        "the away mark is stored before the merge"
    );

    let merged = team.merge("mergedrm01").await.expect("merge the remote worker");
    assert_eq!(merged.status, WorkerStatus::Merged);
    let remote = merged
        .remote
        .expect("the remote record stays for history and display");
    assert_eq!(
        remote.offline_since_ms, None,
        "a merged worker's host is not away any more"
    );
    let stored = team.worker("mergedrm01").await.expect("the merged worker");
    assert_eq!(
        stored.remote.and_then(|remote| remote.offline_since_ms),
        None
    );
}

#[tokio::test]
async fn team_status_hides_host_offline_for_finished_workers() {
    crate::mnemo2::test_budget::within_budget("team_status_hides_host_offline_for_finished_workers", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let mut finished = reviewed_worker(root.path(), "00000001000000000001");
        finished.status = WorkerStatus::Completed;
        let mut active = reviewed_worker(root.path(), "00000001000000000002");
        active.status = WorkerStatus::Working;
        let mut interrupted = reviewed_worker(root.path(), "00000001000000000003");
        interrupted.status = WorkerStatus::Interrupted;
        for worker in [&mut finished, &mut active, &mut interrupted] {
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
        }
        let team = open_test_team(
            &git,
            root.path(),
            state.path(),
            vec![finished, active, interrupted],
        )
        .await;
        // The host monitor marked the host away while the workers ran: one has
        // finished, one was working, one had its turn interrupted.
        for id in [
            "00000001000000000001",
            "00000001000000000002",
            "00000001000000000003",
        ] {
            team.update_worker(id, |worker| {
                if let Some(remote) = worker.remote.as_mut() {
                    remote.offline_since_ms = Some(phase3::now_ms() as u64 - 30_000);
                }
            })
            .await;
        }

        let answer = team_status_answer(&team, json!({})).await;
        let entries = answer["result"].as_array().expect("a worker array");
        let by_id = |id: &str| {
            entries
                .iter()
                .find(|entry| entry["id"] == id)
                .unwrap_or_else(|| panic!("{id} listed: {answer}"))
        };
        assert_eq!(by_id("00000001000000000001")["host"], "mac-mini");
        assert!(
            by_id("00000001000000000001").get("host_offline_s").is_none(),
            "a finished worker's host is not reported away: {answer}"
        );
        for id in ["00000001000000000002", "00000001000000000003"] {
            let entry = by_id(id);
            assert_eq!(entry["host"], "mac-mini", "{answer}");
            let offline = entry["host_offline_s"]
                .as_u64()
                .unwrap_or_else(|| panic!("an unfinished worker's host is away: {answer}"));
            assert!(offline >= 30, "the mark I set has aged: {answer}");
        }
        // An interrupted worker keeps the away state: it decides whether the turn
        // can be resumed on that host.
        assert_eq!(
            by_id("00000001000000000003")["status"], "interrupted",
            "{answer}"
        );
        team.shutdown().await;
    })
    .await;
}

