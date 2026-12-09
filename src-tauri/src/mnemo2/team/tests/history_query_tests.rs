//! `history_query`: the lead-only read-only SQL surface over the project's own
//! history files, and the thirty-second cache in front of it.
use super::*;
use crate::mnemo2::team::lead_tools::{history_builds, history_test_lock};

/// One `.coding/logs/trace-index.jsonl` line: a model call the `llm_requests`
/// table answers from.
fn trace_line(id: &str, agent: &str) -> String {
    format!(
        "{}\n",
        json!({
            "id": id,
            "ts_ms": 1000,
            "model": "test/one",
            "provider": "test",
            "usage": {"prompt": 10, "completion": 5},
            "attribution": {"agent_name": agent, "plan_id": "plan0001"}
        })
    )
}

/// Write `lines` to the project's trace index under the ledger root.
fn write_trace(root: &std::path::Path, lines: &[String]) {
    let logs = root.join(".coding").join("logs");
    std::fs::create_dir_all(&logs).expect("logs dir");
    std::fs::write(logs.join("trace-index.jsonl"), lines.concat()).expect("write the trace index");
}

/// A team open on `root`, with `state` holding the (empty) ledger.
async fn history_team(
    git: &TestGit,
    root: &std::path::Path,
    state: &std::path::Path,
) -> TeamRuntime {
    init_git(git, root);
    open_test_team(git, root, state, Vec::new()).await
}

/// `history_query` is offered to the lead only, with the documented schema.
#[tokio::test]
async fn history_query_is_a_lead_tool() {
    crate::mnemo2::test_budget::within_budget("history_query_is_a_lead_tool", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        let team = history_team(&git, root.path(), state.path()).await;

        let tool = team
            .lead_host_tools()
            .into_iter()
            .find(|tool| tool.name == "history_query")
            .expect("the lead is offered history_query");
        assert_eq!(
            tool.parameters,
            json!({"type":"object","properties":{
                "sql":{"type":"string","description":"One read-only SELECT or WITH statement over the history tables. Omit it to list the tables, their columns and sample rows."}
            }}),
            "the schema the lead receives"
        );
        assert_eq!(tool.safety, SafetyLevel::AutoRun);
        assert_eq!(tool.timeout_ms, Some(15_000));
        assert!(
            !team
                .worker_host_tools()
                .iter()
                .any(|tool| tool.name == "history_query"),
            "a worker is not offered history_query"
        );

        team.shutdown().await;
    })
    .await;
}

/// Without `sql` the answer describes the tables; with a SELECT it answers from
/// the project's real trace index.
#[tokio::test]
async fn history_query_describes_and_answers() {
    crate::mnemo2::test_budget::within_budget("history_query_describes_and_answers", async move {
        let _guard = history_test_lock().await;
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        write_trace(root.path(), &[trace_line("call-1", "lead")]);
        let team = history_team(&git, root.path(), state.path()).await;

        let described = team.handle_lead_host_tool("history_query", json!({})).await;
        assert!(described.success, "{}", described.output);
        for table in [
            "llm_requests",
            "routing_events",
            "findings",
            "workers",
            "checks",
            "plans",
            "backlog",
        ] {
            assert!(described.output.contains(table), "{}", described.output);
        }
        assert!(
            described.output.contains("agent_name"),
            "the llm_requests columns: {}",
            described.output
        );
        assert!(
            described.output.contains("  row: id=call-1"),
            "the llm_requests sample row: {}",
            described.output
        );

        let answer = team
            .handle_lead_host_tool(
                "history_query",
                json!({"sql": "SELECT id, model, prompt_tokens FROM llm_requests"}),
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        assert!(answer.output.contains("call-1"), "{}", answer.output);
        assert!(answer.output.contains("test/one"), "{}", answer.output);
        assert!(answer.output.contains("prompt_tokens"), "{}", answer.output);
        assert!(answer.output.contains("10"), "{}", answer.output);

        team.shutdown().await;
    })
    .await;
}

/// A writing statement is refused with the read-only message.
#[tokio::test]
async fn history_query_refuses_a_write() {
    crate::mnemo2::test_budget::within_budget("history_query_refuses_a_write", async move {
        let _guard = history_test_lock().await;
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        let team = history_team(&git, root.path(), state.path()).await;

        let refused = team
            .handle_lead_host_tool("history_query", json!({"sql": "DELETE FROM findings"}))
            .await;
        assert!(!refused.success, "{}", refused.output);
        assert!(
            refused.output.contains("read-only SELECT or WITH"),
            "{}",
            refused.output
        );

        team.shutdown().await;
    })
    .await;
}

/// A second call within the window reuses the built database; a changed source
/// file rebuilds it.
#[tokio::test]
async fn history_query_reuses_the_loaded_history() {
    crate::mnemo2::test_budget::within_budget("history_query_reuses_the_loaded_history", async move {
        let _guard = history_test_lock().await;
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        write_trace(root.path(), &[trace_line("call-1", "lead")]);
        let team = history_team(&git, root.path(), state.path()).await;
        let count_sql = json!({"sql": "SELECT count(*) AS n FROM llm_requests"});

        let before = history_builds();
        let first = team.handle_lead_host_tool("history_query", count_sql.clone()).await;
        assert!(first.success, "{}", first.output);
        assert!(first.output.contains('1'), "{}", first.output);
        assert_eq!(
            history_builds(),
            before + 1,
            "the first call builds the database"
        );

        let cached = team.handle_lead_host_tool("history_query", count_sql.clone()).await;
        assert!(cached.success, "{}", cached.output);
        assert_eq!(cached.output, first.output, "the cached database answers");
        assert_eq!(
            history_builds(),
            before + 1,
            "a second call over unchanged files does not reload"
        );

        write_trace(
            root.path(),
            &[trace_line("call-1", "lead"), trace_line("call-2", "lead")],
        );
        let rebuilt = team.handle_lead_host_tool("history_query", count_sql).await;
        assert!(rebuilt.success, "{}", rebuilt.output);
        assert!(rebuilt.output.contains('2'), "{}", rebuilt.output);
        assert_eq!(
            history_builds(),
            before + 2,
            "a changed source file rebuilds the database"
        );

        team.shutdown().await;
    })
    .await;
}
