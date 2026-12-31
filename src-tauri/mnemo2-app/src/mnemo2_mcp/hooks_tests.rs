// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Tests for the hook modes and `wait`, against a fake Mnemo2 endpoint.

use super::*;
use crate::testutil::{health, json_reply, FakeServer, Reply, Sandbox};
use std::sync::Arc;

/// A fake Mnemo2 with `project` open whose `path` route answers `reply`.
fn server_with(sandbox: &Sandbox, path: &'static str, reply: Value) -> FakeServer {
    let project = sandbox.project_str();
    let server = FakeServer::start("tok", move |req| {
        if req.path == "/health" {
            health(55, Some(&project))
        } else if req.path == path {
            json_reply(reply.clone())
        } else {
            Reply::Status(404, String::new())
        }
    });
    sandbox.write_run(55, server.port, "tok", Some(&sandbox.project_str()));
    server
}

fn hook_stdin(cwd: &std::path::Path, extra: Value) -> String {
    let mut input = json!({ "cwd": cwd.to_string_lossy(), "session_id": "s-1" });
    if let (Some(map), Some(more)) = (input.as_object_mut(), extra.as_object()) {
        map.extend(more.clone());
    }
    input.to_string()
}

fn parsed(output: Option<String>) -> Value {
    serde_json::from_str(&output.expect("hook output")).expect("hook output is JSON")
}

fn notices_reply(
    attached: bool,
    notices: &[&str],
    active_workers: u32,
    waiter_alive: bool,
    summary: &str,
) -> Value {
    json!({
        "attached": attached,
        "notices": notices,
        "active_workers": active_workers,
        "waiter_alive": waiter_alive,
        "summary": summary,
    })
}

/// The waiter lines the hooks teach, pinned word for word: the follow form
/// for Claude Code's Monitor tool, then the background fallback.
fn waiter_text(env: &Env, session: Option<&str>) -> String {
    let helper = env.helper.display();
    let named = session.map(|session| format!(" --session {session}")).unwrap_or_default();
    format!(
        "Start it once with Claude Code's Monitor tool (one line per notice, it keeps running): \
         \"{helper}\" wait --follow{named}. Fallback without Monitor, as a background command \
         restarted after each return: Bash: \"{helper}\" wait{named} \u{2014} PowerShell: & \"{helper}\" wait{named}"
    )
}

// ---- notices --drain -------------------------------------------------------

#[test]
fn drain_prints_the_queued_notices_as_post_tool_use_context() {
    let sandbox = Sandbox::new();
    let server = server_with(
        &sandbox,
        "/lead/notices",
        notices_reply(true, &["worker a finished its turn", "worker b failed"], 1, false, "board"),
    );
    let env = sandbox.env();
    let output = notices(
        &env,
        NoticesMode::Drain,
        &hook_stdin(&sandbox.deep, json!({ "hook_event_name": "PostToolUse", "tool_name": "Bash" })),
    );
    // Workers are running and no waiter: the context repeats the waiter
    // command named for this session, so a compacted session still finds it.
    assert_eq!(
        parsed(output),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PostToolUse",
                "additionalContext": format!(
                    "Mnemo notices:\n- worker a finished its turn\n- worker b failed\n\n\
                     1 Mnemo worker(s) are still running and no waiter is active. \
                     Start one so you are woken when one reports. {}",
                    waiter_text(&env, Some("s-1"))
                ),
            }
        })
    );
    let sent = server.requests_to("/lead/notices");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].json(),
        json!({
            "root": sandbox.project_str(),
            "mode": "drain",
            "session": "s-1",
            "max_chars": HOOK_NOTICE_CHARS,
        })
    );
}

/// Claude Code shows long hook context only as a file preview, so the server
/// keeps notices that do not fit queued; the hook says so instead of showing a
/// cut-off notice.
#[test]
fn drain_names_the_notices_too_long_for_a_hook() {
    let sandbox = Sandbox::new();
    let mut reply = notices_reply(true, &["short one"], 0, false, "");
    reply["held"] = json!(1);
    let _server = server_with(&sandbox, "/lead/notices", reply);
    let output = notices(&sandbox.env(), NoticesMode::Drain, &hook_stdin(&sandbox.deep, json!({})));
    assert_eq!(
        parsed(output)["hookSpecificOutput"]["additionalContext"],
        "Mnemo notices:\n- short one\n\n1 more Mnemo notice(s) are queued and too long to show here: call team_status, whose result carries them in full."
    );

    let only_held = Sandbox::new();
    let mut reply = notices_reply(true, &[], 0, false, "");
    reply["held"] = json!(2);
    let _server = server_with(&only_held, "/lead/notices", reply);
    let output = notices(&only_held.env(), NoticesMode::Drain, &hook_stdin(&only_held.deep, json!({})));
    assert_eq!(
        parsed(output)["hookSpecificOutput"]["additionalContext"],
        "2 more Mnemo notice(s) are queued and too long to show here: call team_status, whose result carries them in full."
    );
}

#[test]
fn drain_prints_nothing_without_notices() {
    let sandbox = Sandbox::new();
    let _server = server_with(&sandbox, "/lead/notices", notices_reply(true, &[], 2, false, "board"));
    let output = notices(&sandbox.env(), NoticesMode::Drain, &hook_stdin(&sandbox.deep, json!({})));
    assert!(output.is_none());
}

#[test]
fn hooks_are_silent_and_never_touch_the_network_without_a_matching_instance() {
    let sandbox = Sandbox::new();
    // An instance exists, but for another project.
    let elsewhere = sandbox.elsewhere.to_string_lossy().into_owned();
    let server = FakeServer::start("tok", |_| json_reply(json!({})));
    sandbox.write_run(66, server.port, "tok", Some(&elsewhere));
    let env = sandbox.env();
    let stdin = hook_stdin(&sandbox.deep, json!({}));
    let started = std::time::Instant::now();
    assert!(notices(&env, NoticesMode::Drain, &stdin).is_none());
    assert!(notices(&env, NoticesMode::SessionStart, &stdin).is_none());
    assert!(notices(&env, NoticesMode::StopCheck, &stdin).is_none());
    let gate_input = hook_stdin(
        &sandbox.deep,
        json!({ "tool_name": "Agent", "tool_input": { "subagent_type": "general-purpose" } }),
    );
    assert!(gate_agent(&env, &gate_input).is_none());
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    assert!(server.requests().is_empty());
}

#[test]
fn a_failing_instance_means_no_output() {
    let sandbox = Sandbox::new();
    let project = sandbox.project_str();
    let server = FakeServer::start("tok", move |req| {
        if req.path == "/health" {
            health(55, Some(&project))
        } else {
            Reply::Status(500, "boom".to_string())
        }
    });
    sandbox.write_run(55, server.port, "tok", Some(&sandbox.project_str()));
    let env = sandbox.env();
    let stdin = hook_stdin(&sandbox.deep, json!({ "stop_hook_active": false }));
    assert!(notices(&env, NoticesMode::Drain, &stdin).is_none());
    assert!(notices(&env, NoticesMode::StopCheck, &stdin).is_none());
    assert!(gate_agent(&env, &stdin).is_none());
}

#[test]
fn the_root_comes_from_stdin_cwd_then_claude_project_dir_then_the_process_cwd() {
    let sandbox = Sandbox::new();
    let reply = notices_reply(true, &["n1"], 0, false, "");
    let _server = server_with(&sandbox, "/lead/notices", reply);
    let mut env = sandbox.env();

    // stdin cwd inside the project wins over everything else.
    env.process_cwd = sandbox.elsewhere.clone();
    assert!(notices(&env, NoticesMode::Drain, &hook_stdin(&sandbox.deep, json!({}))).is_some());
    // No cwd in the JSON: CLAUDE_PROJECT_DIR.
    env.project_dir = Some(sandbox.project.clone());
    assert!(notices(&env, NoticesMode::Drain, "{}").is_some());
    // Unparseable stdin behaves the same.
    assert!(notices(&env, NoticesMode::Drain, "not json").is_some());
    // Neither: the process cwd.
    env.project_dir = None;
    assert!(notices(&env, NoticesMode::Drain, "{}").is_none());
    env.process_cwd = sandbox.deep.clone();
    assert!(notices(&env, NoticesMode::Drain, "").is_some());
}

// ---- notices --session-start ----------------------------------------------

#[test]
fn session_start_adds_the_summary_any_queued_notices_and_the_waiter_command() {
    let sandbox = Sandbox::new();
    let server = server_with(
        &sandbox,
        "/lead/notices",
        notices_reply(true, &["worker c merged"], 1, false, "Mnemo: board 3 open, 1 worker, lead model X."),
    );
    let env = sandbox.env();
    let output = notices(
        &env,
        NoticesMode::SessionStart,
        &hook_stdin(&sandbox.deep, json!({ "hook_event_name": "SessionStart", "source": "startup" })),
    );
    // The session is taught its own waiter command right away: it names the
    // session, so only its own hooks can re-attach it after an idle release.
    assert_eq!(
        parsed(output),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": format!(
                    "Mnemo: board 3 open, 1 worker, lead model X.\n\nMnemo notices:\n- worker c merged\n\n\
                     Whenever you start a Mnemo waiter, use these commands (they name your Claude Code \
                     session, so your own hooks can re-attach you after an idle release). {}",
                    waiter_text(&env, Some("s-1"))
                ),
            }
        })
    );
    assert_eq!(server.requests_to("/lead/notices")[0].json()["mode"], "drain");
}

#[test]
fn session_start_with_only_a_summary_and_not_attached() {
    let sandbox = Sandbox::new();
    let _server = server_with(&sandbox, "/lead/notices", notices_reply(true, &[], 0, false, "Mnemo: idle."));
    let env = sandbox.env();
    let output = notices(&env, NoticesMode::SessionStart, &hook_stdin(&sandbox.deep, json!({})));
    assert_eq!(
        parsed(output)["hookSpecificOutput"]["additionalContext"],
        format!(
            "Mnemo: idle.\n\n\
             Whenever you start a Mnemo waiter, use these commands (they name your Claude Code \
             session, so your own hooks can re-attach you after an idle release). {}",
            waiter_text(&env, Some("s-1"))
        )
    );

    // SessionStart can run before MCP `initialize` attaches the lead, so an
    // unattached reply with a summary still reaches the session.
    let other = Sandbox::new();
    let _server = server_with(&other, "/lead/notices", notices_reply(false, &["x"], 0, false, "Mnemo: idle."));
    let output = notices(&other.env(), NoticesMode::SessionStart, &hook_stdin(&other.deep, json!({})));
    let context = parsed(output)["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("context")
        .to_string();
    assert!(context.starts_with("Mnemo: idle."), "{context}");
    assert!(context.contains("- x"), "{context}");

    // With nothing else to say, the waiter command alone still reaches the
    // session: it is the one line the session cannot reconstruct itself.
    let empty = Sandbox::new();
    let _server = server_with(&empty, "/lead/notices", notices_reply(false, &[], 0, false, ""));
    let output = notices(&empty.env(), NoticesMode::SessionStart, &hook_stdin(&empty.deep, json!({})));
    let value = parsed(output);
    let context = value["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("context");
    assert!(context.contains("wait --session s-1"), "{context}");
    assert!(!context.contains("Mnemo notices"), "{context}");
}

// ---- notices --stop-check --------------------------------------------------

#[test]
fn stop_check_blocks_when_workers_run_and_nobody_waits() {
    let sandbox = Sandbox::new();
    let server = server_with(&sandbox, "/lead/notices", notices_reply(true, &[], 2, false, ""));
    let env = sandbox.env();
    let output = notices(&env, NoticesMode::StopCheck, &hook_stdin(&sandbox.deep, json!({ "stop_hook_active": false })));
    let value = parsed(output);
    assert_eq!(value["decision"], "block");
    assert_eq!(
        value["reason"],
        format!(
            "2 Mnemo worker(s) are still running and no waiter is active. Start one so you are woken when one reports. {}",
            waiter_text(&env, Some("s-1"))
        )
    );
    // The check must not consume notices.
    assert_eq!(server.requests_to("/lead/notices")[0].json()["mode"], "peek");
}

#[test]
fn stop_check_lets_claude_stop_in_every_other_case() {
    let stdin = |sandbox: &Sandbox, active: bool| {
        hook_stdin(&sandbox.deep, json!({ "stop_hook_active": active }))
    };
    // No active workers.
    let sandbox = Sandbox::new();
    let _server = server_with(&sandbox, "/lead/notices", notices_reply(true, &[], 0, false, ""));
    assert!(notices(&sandbox.env(), NoticesMode::StopCheck, &stdin(&sandbox, false)).is_none());
    // A waiter is alive.
    let sandbox = Sandbox::new();
    let _server = server_with(&sandbox, "/lead/notices", notices_reply(true, &[], 3, true, ""));
    assert!(notices(&sandbox.env(), NoticesMode::StopCheck, &stdin(&sandbox, false)).is_none());
    // No external lead attached.
    let sandbox = Sandbox::new();
    let _server = server_with(&sandbox, "/lead/notices", notices_reply(false, &[], 3, false, ""));
    assert!(notices(&sandbox.env(), NoticesMode::StopCheck, &stdin(&sandbox, false)).is_none());
}

#[test]
fn stop_check_never_blocks_twice_in_a_row() {
    let sandbox = Sandbox::new();
    let server = server_with(&sandbox, "/lead/notices", notices_reply(true, &[], 2, false, ""));
    let output = notices(
        &sandbox.env(),
        NoticesMode::StopCheck,
        &hook_stdin(&sandbox.deep, json!({ "stop_hook_active": true })),
    );
    assert!(output.is_none());
    assert!(server.requests_to("/lead/notices").is_empty(), "no need to ask");
}

// ---- subagents --------------------------------------------------------------

#[test]
fn a_subagents_tool_calls_leave_the_leads_notices_alone() {
    let sandbox = Sandbox::new();
    let server = server_with(
        &sandbox,
        "/lead/notices",
        notices_reply(true, &["worker a finished its turn"], 2, false, "board"),
    );
    let env = sandbox.env();
    let subagent = hook_stdin(&sandbox.deep, json!({ "agent_id": "agent-7f3a", "agent_type": "Explore" }));
    assert!(notices(&env, NoticesMode::Drain, &subagent).is_none());
    assert!(notices(&env, NoticesMode::StopCheck, &subagent).is_none());
    // Only the PostToolUse one says the lead's session is still there:
    // presence, never a drain, a re-attach or a stop check.
    let sent = server.requests_to("/lead/notices");
    assert_eq!(sent.len(), 1, "one presence ping and nothing else");
    assert_eq!(
        sent[0].json(),
        json!({ "root": sandbox.project_str(), "mode": "presence", "session": "s-1" })
    );

    // The same hook for the lead itself (no agent_id, or an empty one) drains.
    for extra in [json!({}), json!({ "agent_id": "" }), json!({ "agent_id": "  " }), json!({ "agent_id": null })] {
        let output = notices(&env, NoticesMode::Drain, &hook_stdin(&sandbox.deep, extra.clone()));
        assert!(output.is_some(), "{extra}");
    }
    assert_eq!(server.requests_to("/lead/notices").len(), 5);
}

/// A subagent hook that names no session cannot prove it is the lead's: it
/// sends nothing at all.
#[test]
fn a_subagent_hook_without_a_session_sends_no_presence() {
    let sandbox = Sandbox::new();
    let server = server_with(&sandbox, "/lead/notices", notices_reply(true, &["n"], 2, false, ""));
    let stdin = json!({ "cwd": sandbox.deep.to_string_lossy(), "agent_id": "agent-1" }).to_string();
    assert!(notices(&sandbox.env(), NoticesMode::Drain, &stdin).is_none());
    assert!(server.requests().is_empty());
}

#[test]
fn session_start_is_not_affected_by_an_agent_id() {
    let sandbox = Sandbox::new();
    let server = server_with(&sandbox, "/lead/notices", notices_reply(true, &[], 0, false, "Mnemo: idle."));
    let output = notices(
        &sandbox.env(),
        NoticesMode::SessionStart,
        &hook_stdin(&sandbox.deep, json!({ "agent_id": "agent-1" })),
    );
    // The subagent gate must not suppress the session-start context (here:
    // the summary plus the waiter command named for this session).
    let value = parsed(output);
    let context = value["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("context");
    assert!(context.starts_with("Mnemo: idle."), "{context}");
    assert!(context.contains("wait --session s-1"), "{context}");
    assert_eq!(server.requests_to("/lead/notices").len(), 1);
}

// ---- gate-agent ------------------------------------------------------------

fn gate_input(sandbox: &Sandbox, tool_name: &str, tool_input: Value) -> String {
    hook_stdin(
        &sandbox.deep,
        json!({ "hook_event_name": "PreToolUse", "tool_name": tool_name, "tool_input": tool_input }),
    )
}

#[test]
fn gate_agent_asks_when_the_server_says_ask() {
    let sandbox = Sandbox::new();
    let server = server_with(
        &sandbox,
        "/lead/gate-agent",
        json!({ "decision": "ask", "reason": "Mnemo workers should do this; ask the user first." }),
    );
    let output = gate_agent(
        &sandbox.env(),
        &gate_input(&sandbox, "Agent", json!({ "subagent_type": "general-purpose", "prompt": "x" })),
    );
    assert_eq!(
        parsed(output),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "ask",
                "permissionDecisionReason": "Mnemo workers should do this; ask the user first.",
            }
        })
    );
    let sent = server.requests_to("/lead/gate-agent");
    assert_eq!(
        sent[0].json(),
        json!({
            "root": sandbox.project_str(),
            "subagent_type": "general-purpose",
            "prompt": "x",
        })
    );
}

#[test]
fn gate_agent_prints_nothing_on_allow() {
    let sandbox = Sandbox::new();
    let server = server_with(&sandbox, "/lead/gate-agent", json!({ "decision": "allow", "reason": "" }));
    let output = gate_agent(&sandbox.env(), &gate_input(&sandbox, "Agent", json!({ "subagent_type": "Explore" })));
    assert!(output.is_none());
    assert_eq!(server.requests_to("/lead/gate-agent")[0].json()["subagent_type"], "Explore");
}

#[test]
fn gate_agent_names_untyped_calls_for_the_server() {
    let sandbox = Sandbox::new();
    let server = server_with(&sandbox, "/lead/gate-agent", json!({ "decision": "allow", "reason": "" }));
    let env = sandbox.env();
    assert!(gate_agent(&env, &gate_input(&sandbox, "Task", json!({ "prompt": "x" }))).is_none());
    assert!(gate_agent(&env, &gate_input(&sandbox, "Workflow", json!({ "script": "x" }))).is_none());
    let sent: Vec<Value> = server
        .requests_to("/lead/gate-agent")
        .iter()
        .map(|req| req.json()["subagent_type"].clone())
        .collect();
    assert_eq!(sent, vec![json!("general-purpose"), json!("Workflow")]);
}

#[test]
fn gate_agent_gives_ask_a_default_reason() {
    let sandbox = Sandbox::new();
    let _server = server_with(&sandbox, "/lead/gate-agent", json!({ "decision": "ask" }));
    let output = gate_agent(&sandbox.env(), &gate_input(&sandbox, "Agent", json!({})));
    let reason = parsed(output)["hookSpecificOutput"]["permissionDecisionReason"].clone();
    assert!(reason.as_str().is_some_and(|text| !text.is_empty()));
}

#[test]
fn gate_emits_allow_only_for_auto_approve() {
    let sandbox = Sandbox::new();
    let reason = "runs Mnemo worker extagnt0001 (high tier) as a Claude Code agent";
    let _server = server_with(
        &sandbox,
        "/lead/gate-agent",
        json!({ "decision": "allow", "auto_approve": true, "reason": reason }),
    );
    let env = sandbox.env();
    let decided = gate_agent(
        &env,
        &gate_input(
            &sandbox,
            "Agent",
            json!({ "subagent_type": "general-purpose", "isolation": "worktree" }),
        ),
    );
    assert_eq!(
        parsed(decided),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "allow",
                "permissionDecisionReason": reason,
            }
        })
    );

    // An allow Mnemo did not mark stays with Claude Code's own rules.
    let other = Sandbox::new();
    let _server = server_with(
        &other,
        "/lead/gate-agent",
        json!({ "decision": "allow", "auto_approve": false, "reason": reason }),
    );
    assert!(gate_agent(&other.env(), &gate_input(&other, "Agent", json!({}))).is_none());
}

#[test]
fn gate_emits_deny_with_the_server_reason() {
    let sandbox = Sandbox::new();
    let reason = "Mnemo worker extagnt0001 waits for its agent: relaunch with isolation \
                  \"worktree\" (the hook then hands the agent its warm checkout), or, if the \
                  worktree hook cannot place it, launch without isolation with a prompt that \
                  names its checkout C:\\Mnemo\\.worktrees\\agent-x.";
    let _server = server_with(
        &sandbox,
        "/lead/gate-agent",
        json!({ "decision": "deny", "reason": reason }),
    );
    let output = gate_agent(
        &sandbox.env(),
        &gate_input(&sandbox, "Agent", json!({ "subagent_type": "general-purpose" })),
    );
    assert_eq!(
        parsed(output),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": reason,
            }
        })
    );
}

#[test]
fn gate_passes_the_prompt_capped() {
    let sandbox = Sandbox::new();
    let server = server_with(&sandbox, "/lead/gate-agent", json!({ "decision": "ask" }));
    let env = sandbox.env();
    // A short prompt travels unchanged.
    gate_agent(
        &env,
        &gate_input(
            &sandbox,
            "Agent",
            json!({ "subagent_type": "general-purpose", "prompt": "name the checkout" }),
        ),
    );
    // A huge one is cut to the cap: the gate only looks for the checkout path.
    let huge = format!("{}checkout", "x".repeat(GATE_PROMPT_BYTES));
    gate_agent(
        &env,
        &gate_input(
            &sandbox,
            "Agent",
            json!({ "subagent_type": "general-purpose", "prompt": huge }),
        ),
    );
    // The cut lands on a character boundary even mid-character.
    let wide = "é".repeat(GATE_PROMPT_BYTES);
    gate_agent(
        &env,
        &gate_input(
            &sandbox,
            "Agent",
            json!({ "subagent_type": "general-purpose", "prompt": wide }),
        ),
    );
    let sent = server.requests_to("/lead/gate-agent");
    assert_eq!(sent[0].json()["prompt"], "name the checkout");
    let plain = sent[1].json()["prompt"].as_str().expect("capped prompt").to_string();
    assert_eq!(plain.len(), GATE_PROMPT_BYTES);
    assert!(plain.chars().all(|c| c == 'x'), "cut on the cap");
    let wide = sent[2].json()["prompt"].as_str().expect("capped prompt").to_string();
    assert!(wide.len() <= GATE_PROMPT_BYTES, "{}", wide.len());
    assert!(wide.len() > GATE_PROMPT_BYTES - 4, "{}", wide.len());
    assert!(wide.chars().all(|c| c == 'é'), "cut on a character boundary");
}

#[test]
fn gate_denies_when_the_checkout_is_past_the_prompt_cap() {
    let sandbox = Sandbox::new();
    let checkout = r"C:\Mnemo\.worktrees\agent-x";
    let reason = format!("Mnemo worker extagnt0001 waits for its agent: names {checkout}");
    // The server sees no checkout in the prompt it gets, so it denies.
    let server = server_with(
        &sandbox,
        "/lead/gate-agent",
        json!({ "decision": "deny", "reason": reason }),
    );
    let prompt = format!("{} Work in {checkout}.", "x".repeat(GATE_PROMPT_BYTES));
    let output = gate_agent(
        &sandbox.env(),
        &gate_input(
            &sandbox,
            "Agent",
            json!({ "subagent_type": "general-purpose", "prompt": prompt }),
        ),
    );
    let sent = server.requests_to("/lead/gate-agent");
    let sent_prompt = sent[0].json()["prompt"].as_str().expect("capped prompt").to_string();
    assert_eq!(sent_prompt.len(), GATE_PROMPT_BYTES);
    assert!(!sent_prompt.contains(checkout), "the checkout lies past the cap");
    let decision = parsed(output);
    assert_eq!(decision["hookSpecificOutput"]["permissionDecision"], "deny", "{decision}");
    assert_eq!(decision["hookSpecificOutput"]["permissionDecisionReason"], reason.as_str());
}

// ---- hint --pre-search -----------------------------------------------------

fn search_input(sandbox: &Sandbox, tool_name: &str, tool_input: Value) -> String {
    hook_stdin(
        &sandbox.deep,
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": tool_name,
            "tool_input": tool_input,
        }),
    )
}

/// The `additionalContext` a hinted search earns, asserting the hook JSON
/// shape on the way; `None` when the hook stays silent.
fn hint_context(sandbox: &Sandbox, tool_name: &str, tool_input: Value) -> Option<String> {
    let output = hint(&sandbox.env(), &search_input(sandbox, tool_name, tool_input))?;
    let value = parsed(Some(output));
    let hook = &value["hookSpecificOutput"];
    assert_eq!(hook["hookEventName"], "PreToolUse");
    // A hint never decides anything: the search it rides on always runs.
    assert!(hook.get("permissionDecision").is_none(), "{value}");
    Some(hook["additionalContext"].as_str().expect("context").to_string())
}

#[test]
fn the_hint_points_an_identifier_search_at_the_code_graph() {
    let sandbox = Sandbox::new();
    sandbox.register(&[&sandbox.project]);
    let context = hint_context(&sandbox, "Grep", json!({ "pattern": "attach_external_lead" }))
        .expect("a hint for an identifier");
    assert!(
        context.contains(r#"graph_search {"query": "attach_external_lead"}"#),
        "{context}"
    );
    assert!(context.contains(r#"search {"pattern": "attach_external_lead"}"#), "{context}");
    assert!(context.contains("select:mcp__plugin_mnemo_mnemo__graph_search"), "{context}");
    assert!(context.contains("select:mcp__plugin_mnemo_mnemo__search"), "{context}");
    assert!(context.contains("Grep still runs"), "{context}");
}

#[test]
fn the_hint_reads_declaration_and_qualified_patterns() {
    let sandbox = Sandbox::new();
    sandbox.register(&[&sandbox.project]);
    for (pattern, query) in [
        ("fn attach_external_lead", "attach_external_lead"),
        ("struct TeamManager", "TeamManager"),
        ("SteeringStats::shared()", "shared"),
        ("TeamManager", "TeamManager"),
        ("snake_case_name", "snake_case_name"),
        ("attachWorker", "attachWorker"),
    ] {
        let context =
            hint_context(&sandbox, "Grep", json!({ "pattern": pattern })).expect(pattern);
        assert!(
            context.contains(&format!(r#"graph_search {{"query": "{query}"}}"#)),
            "{pattern}: {context}"
        );
    }
}

#[test]
fn the_hint_points_a_knowledge_lookup_at_memory_search() {
    let sandbox = Sandbox::new();
    sandbox.register(&[&sandbox.project]);
    for input in [
        json!({ "pattern": "DECISION: cache eviction" }),
        json!({ "pattern": ".coding/knowledge/**/*.md" }),
        json!({ "pattern": "cache eviction", "path": ".coding/knowledge" }),
    ] {
        let context = hint_context(&sandbox, "Grep", input.clone())
            .unwrap_or_else(|| panic!("no hint for {input}"));
        assert!(context.contains("memory_search"), "{input}: {context}");
        assert!(context.contains("select:mcp__plugin_mnemo_mnemo__memory_search"), "{input}: {context}");
        assert!(!context.contains("graph_search"), "{input}: {context}");
    }
    let context = hint_context(&sandbox, "Grep", json!({ "pattern": "BUG: worker merge races" }));
    let context = context.expect("a memory hint");
    assert!(context.contains(r#"memory_search {"query": "worker merge races"}"#), "{context}");
}

#[test]
fn the_hint_stays_silent_for_prose_regexes_paths_and_other_tools() {
    let sandbox = Sandbox::new();
    sandbox.register(&[&sandbox.project]);
    let env = sandbox.env();
    for tool_input in [
        // Ordinary text and single words: exactly what Grep is for.
        json!({ "pattern": "how does the cache evict entries" }),
        json!({ "pattern": "cache" }),
        // A regex, a path and a file glob.
        json!({ "pattern": "^fn\\s+\\w+" }),
        json!({ "pattern": "src-tauri/src/mnemo2/mcp_server.rs" }),
        json!({ "pattern": "**/*.rs" }),
        // Nothing to search for.
        json!({ "pattern": "" }),
        json!({ "path": "src" }),
    ] {
        let stdin = search_input(&sandbox, "Grep", tool_input.clone());
        assert!(hint(&env, &stdin).is_none(), "{tool_input}");
    }
    // Only Grep and Glob earn a hint; every other tool stays silent.
    for tool in ["Bash", "Read", "Agent", "Task", ""] {
        let stdin = search_input(&sandbox, tool, json!({ "pattern": "attach_external_lead" }));
        assert!(hint(&env, &stdin).is_none(), "{tool}");
    }
}

#[test]
fn the_hint_stays_silent_outside_a_registered_project_without_touching_the_network() {
    let sandbox = Sandbox::new();
    // An instance is running for this project, but the directory is not
    // registered: the hint must not even look at it.
    let server = FakeServer::start("tok", |_| json_reply(json!({})));
    sandbox.write_run(66, server.port, "tok", Some(&sandbox.project_str()));
    let env = sandbox.env();
    let started = std::time::Instant::now();
    let stdin = search_input(&sandbox, "Grep", json!({ "pattern": "attach_external_lead" }));
    assert!(hint(&env, &stdin).is_none());
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    assert!(server.requests().is_empty());
}

#[test]
fn shell_grep_for_an_identifier_gets_the_code_hint() {
    let sandbox = Sandbox::new();
    sandbox.register(&[&sandbox.project]);
    // A shell search that reads files earns the same hint a Grep call does, and
    // says that the command it rides on still runs.
    for (tool, command, query) in [
        (
            "Bash",
            "grep -rn settle_held_manager_core src-tauri/src",
            "settle_held_manager_core",
        ),
        ("Bash", "cd src && rg -n LayaManager", "LayaManager"),
        ("Bash", "git grep -n TeamManager -- src", "TeamManager"),
        (
            "PowerShell",
            "Select-String -Pattern LayaManager -Path src\\*.rs",
            "LayaManager",
        ),
    ] {
        let context = hint_context(&sandbox, tool, json!({ "command": command }))
            .unwrap_or_else(|| panic!("no hint for {command}"));
        assert!(
            context.contains(&format!(r#"graph_search {{"query": "{query}"}}"#)),
            "{command}: {context}"
        );
        assert!(context.contains("The shell command still runs"), "{command}: {context}");
    }
    // A shell search for a typed title asks about project history instead.
    let context = hint_context(&sandbox, "Bash", json!({ "command": r#"rg "DECISION: laya""# }))
        .expect("a memory hint");
    assert!(context.contains(r#"memory_search {"query": "laya"}"#), "{context}");
    assert!(!context.contains("graph_search"), "{context}");
}

#[test]
fn a_shell_command_that_only_filters_output_gets_no_hint() {
    let sandbox = Sandbox::new();
    sandbox.register(&[&sandbox.project]);
    let env = sandbox.env();
    for (tool, command) in [
        // A pipe feeds grep another command's output: that is a filter, not a
        // file search, however the search looks.
        ("Bash", "cargo test 2>&1 | grep FAILED"),
        ("Bash", "git log --oneline | grep fix"),
        ("PowerShell", "Get-Content notes.md | Select-String -Pattern LayaManager"),
        // A regex and a plain word are exactly what grep is for.
        ("Bash", r#"grep -rn "^fn\s+\w+" src"#),
        ("Bash", "grep -rn cache src"),
        // grep with neither a recursive flag nor a path reads stdin.
        ("Bash", "grep -n LayaManager"),
        // Not a search at all.
        ("Bash", "ls -la"),
        ("Bash", ""),
    ] {
        let stdin = search_input(&sandbox, tool, json!({ "command": command }));
        assert!(hint(&env, &stdin).is_none(), "{command}");
    }
}

// ---- hint --pre-search: lead_run for long builds and test runs ------------

/// A PreToolUse input for a shell tool call made in `cwd`.
fn command_input(cwd: &std::path::Path, tool_name: &str, command: &str) -> String {
    hook_stdin(
        cwd,
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": tool_name,
            "tool_input": { "command": command },
        }),
    )
}

/// The `additionalContext` a shell command earns in the lead's checkout,
/// asserting the hook JSON shape on the way; `None` when the hook stays silent.
fn command_hint(sandbox: &Sandbox, tool_name: &str, command: &str) -> Option<String> {
    let output = hint(&sandbox.env(), &command_input(&sandbox.deep, tool_name, command))?;
    let value = parsed(Some(output));
    let hook = &value["hookSpecificOutput"];
    assert_eq!(hook["hookEventName"], "PreToolUse");
    // A hint never decides anything: the command it rides on always runs.
    assert!(hook.get("permissionDecision").is_none(), "{value}");
    Some(hook["additionalContext"].as_str().expect("context").to_string())
}

#[test]
fn long_build_command_gets_the_lead_run_hint() {
    let sandbox = Sandbox::new();
    sandbox.register(&[&sandbox.project]);
    for (tool, command) in [
        ("Bash", "cargo test --workspace"),
        ("Bash", "cargo build --workspace"),
        ("Bash", "cargo clippy --workspace --all-targets"),
        ("Bash", "cargo nextest run"),
        ("Bash", "npm test --workspace mnemo2"),
        ("Bash", "npm run build"),
        ("PowerShell", "npm run check --workspace mnemo2"),
        ("Bash", "npx vitest run"),
        ("Bash", "dotnet test"),
        ("Bash", "dotnet build -c Release"),
        ("Bash", "pytest -q"),
        ("Bash", "go test ./..."),
        ("Bash", "gradle build"),
        ("Bash", "./gradlew test"),
        ("Bash", "mvn -q test"),
        // Trimmed, and after a leading `cd <dir> &&` or `cd <dir>;` prefix.
        ("Bash", "  cargo test --workspace  "),
        ("Bash", "cd src-tauri && cargo test --workspace"),
        ("PowerShell", "cd C:\\Mnemo; cargo test --workspace"),
        ("Bash", "cd \"my dir\" && npm run build"),
    ] {
        let context = command_hint(&sandbox, tool, command)
            .unwrap_or_else(|| panic!("no hint for {command}"));
        let quoted = serde_json::to_string(command.trim()).expect("quoted command");
        let expected = format!("lead_run {{\"command\": {quoted}}}");
        assert!(context.contains(&expected), "{command}: {context}");
        assert!(
            context.contains(".coding/checks.toml commands or [lead_run] commands"),
            "{command}: {context}"
        );
        assert!(context.contains("The shell command still runs."), "{command}: {context}");
        assert!(!context.contains("graph_search"), "{command}: {context}");
    }
}

#[test]
fn long_command_in_a_worker_checkout_gets_no_hint() {
    let sandbox = Sandbox::new();
    sandbox.register(&[&sandbox.project]);
    let env = sandbox.env();
    let pool = sandbox.project.join(".worktrees").join("pool-3");
    let agent = sandbox.project.join(".worktrees").join("agent-x");
    for dir in [&pool, &agent] {
        std::fs::create_dir_all(dir).expect("worktree dir");
        for (tool, command) in [
            ("Bash", "cargo test --workspace"),
            ("PowerShell", "npm run build"),
        ] {
            let stdin = command_input(dir, tool, command);
            assert!(hint(&env, &stdin).is_none(), "{}: {command}", dir.display());
        }
    }
    // The lead's own checkout in the same project still earns the hint.
    let context = command_hint(&sandbox, "Bash", "cargo test --workspace")
        .expect("the lead's checkout is not a worker's");
    assert!(context.contains("lead_run"), "{context}");
}

#[test]
fn ordinary_shell_command_gets_no_lead_run_hint() {
    let sandbox = Sandbox::new();
    sandbox.register(&[&sandbox.project]);
    for (tool, command) in [
        ("Bash", "git status"),
        ("Bash", "ls -la"),
        ("Bash", "cargo fmt"),
        ("Bash", "cargo doc"),
        ("Bash", "npm install"),
        // A word after the prefix must end: another npm script is not one of
        // the long commands.
        ("Bash", "npm run build:mnemo2"),
        ("Bash", "npm run rebuild:mnemo2"),
        ("Bash", "gradlew build"),
        // A pipe feeds a filter: the command it rides on still runs, and no
        // lead_run hint is added on top.
        ("Bash", "cargo test 2>&1 | grep FAILED"),
        ("Bash", "echo cargo test"),
        ("Bash", "cd src"),
        ("Bash", ""),
        ("Read", "cargo test --workspace"),
        ("Grep", "cargo test --workspace"),
    ] {
        assert!(command_hint(&sandbox, tool, command).is_none(), "{tool}: {command}");
    }
}

#[test]
fn long_command_outside_a_project_gets_no_hint() {
    let sandbox = Sandbox::new();
    sandbox.register(&[&sandbox.project]);
    let env = sandbox.env();
    let stdin = command_input(&sandbox.elsewhere, "Bash", "cargo test --workspace");
    assert!(hint(&env, &stdin).is_none());
    // No project registered at all: silent too.
    let fresh = Sandbox::new();
    let stdin = command_input(&fresh.deep, "Bash", "cargo build --workspace");
    assert!(hint(&fresh.env(), &stdin).is_none());
}

// ---- wait ------------------------------------------------------------------

#[test]
fn wait_prints_each_notice_on_its_own_line() {
    let sandbox = Sandbox::new();
    let server = server_with(
        &sandbox,
        "/lead/wait",
        json!({ "notices": ["worker a finished its turn", "worker b needs input"] }),
    );
    let text = wait(&sandbox.env(), 90, None);
    assert_eq!(text, "worker a finished its turn\nworker b needs input");
    let sent = server.requests_to("/lead/wait");
    assert_eq!(sent[0].json(), json!({ "root": sandbox.project_str(), "timeout_s": 90 }));
}

#[test]
fn wait_says_no_events_on_an_empty_list() {
    let sandbox = Sandbox::new();
    let _server = server_with(&sandbox, "/lead/wait", json!({ "notices": [] }));
    // A reply without a status reads as it always did.
    assert_eq!(wait(&sandbox.env(), 5, None), "no events");
}

#[test]
fn wait_reports_each_server_status_distinctly() {
    let say = |reply: Value| {
        let sandbox = Sandbox::new();
        let _server = server_with(&sandbox, "/lead/wait", reply);
        wait(&sandbox.env(), 90, None)
    };
    assert_eq!(say(json!({ "notices": [], "status": "timeout" })), "no events after 90 s");
    assert_eq!(say(json!({ "notices": [], "status": "detached" })), DETACHED);
    assert_eq!(say(json!({ "notices": [], "status": "no_project" })), NO_PROJECT);
    assert_eq!(say(json!({ "notices": [] , "status": "something-new" })), "no events");
    // Notices win over any status, and are printed as before.
    assert_eq!(say(json!({ "notices": ["a", "b"], "status": "notices" })), "a\nb");
    assert_eq!(say(json!({ "notices": ["a"] })), "a");
    // The messages tell the lead what to do instead of restarting blindly.
    assert!(DETACHED.contains("team_status") && DETACHED.contains("before restarting the waiter"));
    assert!(NO_PROJECT.contains("Do not restart the waiter"));
    assert!(NOT_REACHABLE.contains("Do not restart the waiter") && NOT_REACHABLE.contains("team_status"));
    assert_eq!(
        NOT_REACHABLE,
        "Mnemo2 is not reachable for this project. Do not restart the waiter; call team_status once Mnemo2 is running again."
    );
    assert_eq!(
        DETACHED,
        "The Mnemo lead was detached (another session closed or Mnemo2 restarted). Call team_status before restarting the waiter."
    );
}

#[test]
fn wait_without_an_instance_polls_then_says_not_reachable() {
    let sandbox = Sandbox::new();
    let env = sandbox.env(); // 300 ms patience, polling every 20 ms
    let started = Instant::now();
    assert_eq!(wait(&env, 5, None), NOT_REACHABLE);
    let took = started.elapsed();
    assert!(took >= env.wait_reach_timeout, "gave up after only {took:?}");
    assert!(took < env.wait_reach_timeout + Duration::from_secs(2), "{took:?}");
}

#[test]
fn wait_finds_an_instance_that_comes_up_while_it_polls() {
    let sandbox = Sandbox::new();
    let project = sandbox.project_str();
    let server = Arc::new(FakeServer::start("tok", {
        let project = project.clone();
        move |req| match req.path.as_str() {
            "/health" => health(55, Some(&project)),
            "/lead/wait" => json_reply(json!({ "notices": ["worker a finished its turn"], "status": "notices" })),
            _ => Reply::Status(404, String::new()),
        }
    }));
    let mut env = sandbox.env();
    env.wait_reach_timeout = Duration::from_secs(5);
    let (run_dir, port) = (sandbox.run_dir.clone(), server.port);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        crate::testutil::write_run_file(&run_dir, 55, port, "tok", Some(&project), 1);
    });
    assert_eq!(wait(&env, 5, None), "worker a finished its turn");
}

#[test]
fn wait_rides_out_a_restart_of_mnemo2() {
    let sandbox = Sandbox::new();
    let project = sandbox.project_str();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let server = FakeServer::start("tok", {
        let (project, calls) = (project.clone(), calls.clone());
        move |req| match req.path.as_str() {
            "/health" => health(55, Some(&project)),
            // The first wait dies with the old instance, the second is answered.
            "/lead/wait" if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 => {
                Reply::Status(500, String::new())
            }
            "/lead/wait" => json_reply(json!({ "notices": [], "status": "timeout" })),
            _ => Reply::Status(404, String::new()),
        }
    });
    sandbox.write_run(55, server.port, "tok", Some(&project));
    let mut env = sandbox.env();
    env.wait_reach_timeout = Duration::from_secs(5);
    assert_eq!(wait(&env, 7, None), "no events after 7 s");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[test]
fn wait_falls_back_to_claude_project_dir() {
    let sandbox = Sandbox::new();
    let _server = server_with(&sandbox, "/lead/wait", json!({ "notices": ["x"] }));
    let mut env = sandbox.env();
    env.process_cwd = sandbox.elsewhere.clone();
    assert_eq!(wait(&env, 5, None), NOT_REACHABLE);
    env.project_dir = Some(sandbox.project.clone());
    assert_eq!(wait(&env, 5, None), "x");
}

#[test]
fn wait_gives_up_on_an_instance_that_keeps_failing() {
    let sandbox = Sandbox::new();
    let project = sandbox.project_str();
    let server = FakeServer::start("tok", move |req| {
        if req.path == "/health" {
            health(55, Some(&project))
        } else {
            Reply::Status(500, String::new())
        }
    });
    sandbox.write_run(55, server.port, "tok", Some(&sandbox.project_str()));
    let env = sandbox.env();
    let started = Instant::now();
    assert_eq!(wait(&env, 5, None), NOT_REACHABLE);
    assert!(started.elapsed() >= env.wait_reach_timeout);
    // It kept trying while it waited, rather than asking once and quitting.
    assert!(server.requests_to("/lead/wait").len() > 1);
}

#[test]
fn wait_sends_the_session_it_was_named_with() {
    let sandbox = Sandbox::new();
    let server = server_with(&sandbox, "/lead/wait", json!({ "notices": ["x"] }));
    assert_eq!(wait(&sandbox.env(), 5, Some("sess-9")), "x");
    assert_eq!(
        server.requests_to("/lead/wait")[0].json(),
        json!({ "root": sandbox.project_str(), "timeout_s": 5, "session": "sess-9" })
    );
}

#[test]
fn a_hook_without_a_session_id_sends_none() {
    let sandbox = Sandbox::new();
    let server = server_with(&sandbox, "/lead/notices", notices_reply(true, &[], 0, false, ""));
    let stdin = json!({ "cwd": sandbox.deep.to_string_lossy() }).to_string();
    assert!(notices(&sandbox.env(), NoticesMode::Drain, &stdin).is_none());
    assert_eq!(
        server.requests_to("/lead/notices")[0].json(),
        json!({ "root": sandbox.project_str(), "mode": "drain", "max_chars": HOOK_NOTICE_CHARS })
    );
}

#[test]
fn stop_check_without_a_session_id_suggests_the_plain_wait() {
    let sandbox = Sandbox::new();
    let _server = server_with(&sandbox, "/lead/notices", notices_reply(true, &[], 2, false, ""));
    let env = sandbox.env();
    let stdin = json!({
        "cwd": sandbox.deep.to_string_lossy(),
        "stop_hook_active": false,
    })
    .to_string();
    let value = parsed(notices(&env, NoticesMode::StopCheck, &stdin));
    assert_eq!(
        value["reason"],
        format!(
            "2 Mnemo worker(s) are still running and no waiter is active. Start one so you are woken when one reports. {}",
            waiter_text(&env, None)
        )
    );
}

/// The marker a `wait --follow` waiter keeps, as [`FollowMarker`] writes it.
fn write_follow_marker(sandbox: &Sandbox, pid: u32, session: Option<&str>) -> std::path::PathBuf {
    let mut marker = FollowMarker::new(&sandbox.env(), pid, session);
    marker.point_at(&sandbox.project_str());
    let path = sandbox.run_dir.join(format!("waiter-{pid}.json"));
    // Keep the file: the marker's owner here is the test, not a waiter.
    std::mem::forget(marker);
    path
}

#[test]
fn stop_check_counts_a_follow_waiter() {
    // The server sees no open long-poll (the follow waiter is between two
    // rounds), but a live follow waiter for this project and session runs.
    let sandbox = Sandbox::new();
    let _server = server_with(&sandbox, "/lead/notices", notices_reply(true, &[], 2, false, ""));
    let env = sandbox.env();
    let stdin = hook_stdin(&sandbox.deep, json!({ "stop_hook_active": false }));
    let marker = write_follow_marker(&sandbox, std::process::id(), Some("s-1"));
    assert!(notices(&env, NoticesMode::StopCheck, &stdin).is_none(), "no nag while it runs");

    // A waiter named for another session does not count for this one.
    std::fs::remove_file(&marker).expect("marker");
    let other = write_follow_marker(&sandbox, std::process::id(), Some("s-other"));
    assert!(notices(&env, NoticesMode::StopCheck, &stdin).is_some());
    std::fs::remove_file(&other).expect("marker");

    // A marker a killed waiter left behind names a dead pid: it is ignored
    // and cleared.
    let mut child = std::process::Command::new(std::env::current_exe().expect("exe"))
        .arg("--list")
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("spawn");
    let dead = child.id();
    child.wait().expect("exit");
    let stale = write_follow_marker(&sandbox, dead, Some("s-1"));
    assert!(notices(&env, NoticesMode::StopCheck, &stdin).is_some());
    assert!(!stale.exists(), "the stale marker is cleared");
}

#[test]
fn follow_prints_each_notice_as_one_line_and_stops_when_mnemo2_is_gone() {
    let sandbox = Sandbox::new();
    let project = sandbox.project_str();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let server = FakeServer::start("tok", {
        let (project, calls) = (project.clone(), calls.clone());
        move |req| match req.path.as_str() {
            "/health" => health(55, Some(&project)),
            "/lead/wait" => match calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => json_reply(json!({ "notices": ["w1 finished\nits turn", "w2 failed"], "status": "notices" })),
                1 => json_reply(json!({ "notices": [], "status": "timeout" })),
                2 => json_reply(json!({ "notices": ["w3\r\ndone"], "status": "notices" })),
                _ => Reply::Status(500, String::new()),
            },
            _ => Reply::Status(404, String::new()),
        }
    });
    let run = sandbox.write_run(55, server.port, "tok", Some(&project));
    let env = sandbox.env();
    let mut lines = Vec::new();
    let marker = sandbox.run_dir.join(format!("waiter-{}.json", std::process::id()));
    let reason = follow(&env, 1, Some("s-1"), &mut |line| {
        // The marker is up while the waiter runs.
        assert!(marker.exists());
        lines.push(line.to_string());
        if lines.len() == 3 {
            // Mnemo2 goes away after the third notice.
            let _ = std::fs::remove_file(&run);
        }
        true
    });
    assert_eq!(
        lines,
        vec![
            "[mnemo] w1 finished \u{b6} its turn".to_string(),
            "[mnemo] w2 failed".to_string(),
            "[mnemo] w3 \u{b6} done".to_string(),
        ]
    );
    assert!(reason.starts_with("no Mnemo2 instance answered"), "{reason}");
    assert!(!marker.exists(), "the marker goes with the waiter");
    assert_eq!(
        follow_stopped_line("x"),
        "[mnemo] waiter stopped: x"
    );
    // Every round named the session, as the plain wait does.
    for sent in server.requests_to("/lead/wait") {
        assert_eq!(sent.json()["session"], "s-1");
    }
}

#[test]
fn follow_stops_when_the_lead_is_released_or_stdout_closes() {
    let sandbox = Sandbox::new();
    let _server = server_with(&sandbox, "/lead/wait", json!({ "notices": [], "status": "detached" }));
    assert_eq!(follow(&sandbox.env(), 5, None, &mut |_| true), DETACHED);

    let closed = Sandbox::new();
    let _server = server_with(&closed, "/lead/wait", json!({ "notices": ["n"], "status": "notices" }));
    let mut printed = 0;
    let reason = follow(&closed.env(), 5, None, &mut |_| {
        printed += 1;
        false
    });
    assert_eq!(printed, 1);
    assert!(reason.contains("stdout is closed"), "{reason}");
}

#[test]
fn drain_leaves_the_waiter_line_out_when_a_waiter_runs_or_none_works() {
    // A waiter is alive: nothing to teach.
    let sandbox = Sandbox::new();
    let _server = server_with(&sandbox, "/lead/notices", notices_reply(true, &["n1"], 2, true, ""));
    let output = notices(&sandbox.env(), NoticesMode::Drain, &hook_stdin(&sandbox.deep, json!({})));
    assert_eq!(
        parsed(output)["hookSpecificOutput"]["additionalContext"],
        "Mnemo notices:\n- n1"
    );

    // No workers are running: nothing to be woken for.
    let idle = Sandbox::new();
    let _server = server_with(&idle, "/lead/notices", notices_reply(true, &["n1"], 0, false, ""));
    let output = notices(&idle.env(), NoticesMode::Drain, &hook_stdin(&idle.deep, json!({})));
    assert_eq!(
        parsed(output)["hookSpecificOutput"]["additionalContext"],
        "Mnemo notices:\n- n1"
    );
}

#[test]
fn session_start_without_a_session_id_teaches_no_waiter() {
    let sandbox = Sandbox::new();
    let _server = server_with(&sandbox, "/lead/notices", notices_reply(true, &[], 0, false, "Mnemo: idle."));
    let stdin = json!({ "cwd": sandbox.deep.to_string_lossy() }).to_string();
    let output = notices(&sandbox.env(), NoticesMode::SessionStart, &stdin);
    assert_eq!(parsed(output)["hookSpecificOutput"]["additionalContext"], "Mnemo: idle.");
}

// ---- worktree-create / worktree-remove ----------------------------------------

/// `git <args>` in `dir`, asserting success; its trimmed stdout.
fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// `sandbox.elsewhere` as a git repository with one commit: outside any
/// Mnemo project, so the worktree hooks make plain worktrees there.
fn plain_repo(sandbox: &Sandbox) -> std::path::PathBuf {
    let repo = sandbox.elsewhere.clone();
    std::fs::create_dir_all(&repo).expect("repo folder");
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "hello\n").expect("file");
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    repo
}

fn worktree_input(cwd: &std::path::Path, name: &str) -> String {
    hook_stdin(
        cwd,
        json!({
            "hook_event_name": "WorktreeCreate",
            "name": name,
            "transcript_path": "C:/Users/me/.claude/projects/slug/lead-session.jsonl",
        }),
    )
}

/// `sandbox.project` as a git repository with one commit and a linked
/// worktree at `.worktrees/<pool>`: the shape of a Mnemo pool.
fn project_with_pool(sandbox: &Sandbox, pool: &str) -> std::path::PathBuf {
    let repo = sandbox.project.clone();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "hello\n").expect("file");
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let dir = repo.join(".worktrees").join(pool);
    git(&repo, &["worktree", "add", "-q", "-b", &format!("wt/{pool}"), &dir.to_string_lossy()]);
    dir
}

/// Bug 471525a2: Claude Code checks the folder the hook answers by running
/// `git rev-parse` in it (and in the main checkout) with a 2 s limit, and
/// refuses the launch when that fails. The hook must not answer a pool git
/// cannot resolve yet: here the claimed pool is still being provisioned
/// when the claim answers, and only becomes a worktree a moment later.
#[test]
fn worktree_create_answers_only_once_git_can_verify_the_pool() {
    let sandbox = Sandbox::new();
    let repo = sandbox.project.clone();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "hello\n").expect("file");
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let pool = repo.join(".worktrees").join("pool-5");
    let _server = server_with(
        &sandbox,
        "/lead/worktree-claim",
        json!({ "worktree": pool.to_string_lossy(), "worker_id": "agentWork05" }),
    );
    let provisioner = {
        let (repo, pool) = (repo.clone(), pool.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            git(&repo, &["worktree", "add", "-q", "-b", "wt/pool-5", &pool.to_string_lossy()]);
        })
    };
    let answer = worktree_create(&sandbox.env(), &worktree_input(&sandbox.deep, "agent-a1b2c5"))
        .expect("the pool");
    // What Claude Code runs right after the hook answers.
    let verified = std::process::Command::new("git")
        .arg("-C")
        .arg(&answer)
        .args(["rev-parse", "--absolute-git-dir", "--show-toplevel", "--git-common-dir"])
        .output()
        .expect("git runs");
    provisioner.join().expect("provisioned");
    assert_eq!(std::path::PathBuf::from(&answer), pool);
    assert!(
        verified.status.success(),
        "the hook answered {answer} before git could resolve it: {}",
        String::from_utf8_lossy(&verified.stderr)
    );
}

/// The hook's wait follows Claude Code's limit: a check that answers, but
/// slower than the margin under Claude Code's 2 s, is tried again; checks
/// that never settle give up at the budget instead of holding the launch.
#[test]
fn git_readiness_waits_out_slow_git_within_a_budget() {
    let pool = std::path::Path::new("pool");
    let main = std::path::Path::new("main");
    let mut calls = Vec::new();
    let mut probe = |dir: &std::path::Path| {
        calls.push(dir.to_path_buf());
        // The first two rounds are slow, as git is under load.
        if calls.len() <= 4 {
            Ok(Duration::from_millis(1900))
        } else {
            Ok(Duration::from_millis(80))
        }
    };
    assert_eq!(
        await_git_ready(&[pool, main], Duration::from_secs(10), Duration::ZERO, &mut probe),
        Ok(())
    );
    assert_eq!(calls.len(), 6, "{calls:?}");

    let mut failing = |_: &std::path::Path| -> Result<Duration, String> { Err("not a git repository".to_string()) };
    let started = Instant::now();
    let error = await_git_ready(&[pool], Duration::from_millis(200), Duration::from_millis(20), &mut failing)
        .expect_err("never ready");
    assert!(error.contains("not a git repository"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn worktree_create_hands_out_the_claimed_pool() {
    let sandbox = Sandbox::new();
    let pool = project_with_pool(&sandbox, "pool-3");
    let server = server_with(
        &sandbox,
        "/lead/worktree-claim",
        json!({ "worktree": pool.to_string_lossy(), "worker_id": "agentWork01" }),
    );
    let answer = worktree_create(&sandbox.env(), &worktree_input(&sandbox.deep, "agent-a1b2c3"));
    assert_eq!(answer, Ok(pool.to_string_lossy().into_owned()));
    let sent = server.requests_to("/lead/worktree-claim");
    assert_eq!(
        sent[0].json(),
        json!({
            "root": sandbox.project_str(),
            "name": "agent-a1b2c3",
            "transcript_path": "C:/Users/me/.claude/projects/slug/lead-session.jsonl",
        })
    );
}

#[test]
fn worktree_create_reports_a_claim_error() {
    let sandbox = Sandbox::new();
    let _server = server_with(
        &sandbox,
        "/lead/worktree-claim",
        json!({ "error": "2 agent workers wait for their agent (a, b)" }),
    );
    let answer = worktree_create(&sandbox.env(), &worktree_input(&sandbox.deep, "agent-a1b2c3"));
    assert_eq!(answer, Err("2 agent workers wait for their agent (a, b)".to_string()));
}

#[test]
fn worktree_create_refuses_a_name_that_is_a_path() {
    let sandbox = Sandbox::new();
    for name in ["", "..", "a/b", "a\\b", "a b"] {
        assert!(worktree_create(&sandbox.env(), &worktree_input(&sandbox.deep, name)).is_err(), "{name}");
    }
}

#[test]
fn worktree_create_fallback_makes_a_claude_style_worktree() {
    let sandbox = Sandbox::new();
    let repo = plain_repo(&sandbox);
    let answer = worktree_create(&sandbox.env(), &worktree_input(&repo, "agent-plain1"))
        .expect("a plain worktree");
    let dir = repo.join(".claude").join("worktrees").join("agent-plain1");
    assert_eq!(std::path::PathBuf::from(&answer), dir);
    assert_eq!(git(&dir, &["branch", "--show-current"]), "worktree-agent-plain1");
    // The same name again reuses that folder, as Claude Code does.
    let again = worktree_create(&sandbox.env(), &worktree_input(&repo, "agent-plain1"))
        .expect("the same worktree");
    assert_eq!(again, answer);
}

#[test]
fn worktree_remove_removes_plain_worktrees_and_leaves_pools_alone() {
    let sandbox = Sandbox::new();
    let repo = plain_repo(&sandbox);
    let plain = worktree_create(&sandbox.env(), &worktree_input(&repo, "agent-plain2"))
        .expect("a plain worktree");
    let pool = repo.join(".worktrees").join("pool-1");
    git(&repo, &["worktree", "add", "-q", "--detach", &pool.to_string_lossy()]);
    let remove = |path: &str| {
        worktree_remove(
            &sandbox.env(),
            &hook_stdin(&repo, json!({ "hook_event_name": "WorktreeRemove", "worktree_path": path })),
        )
    };
    assert_eq!(remove(&pool.to_string_lossy()), Ok(()));
    assert!(pool.join(".git").exists(), "a pool is never removed by the hook");
    assert_eq!(remove(&plain), Ok(()));
    assert!(!std::path::Path::new(&plain).exists(), "the plain worktree is gone");
    assert_eq!(git(&repo, &["branch", "--list", "worktree-agent-plain2"]), "");
}

#[test]
fn gate_agent_passes_the_isolation_on() {
    let sandbox = Sandbox::new();
    let server = server_with(&sandbox, "/lead/gate-agent", json!({ "decision": "allow", "reason": "" }));
    let env = sandbox.env();
    assert!(gate_agent(
        &env,
        &gate_input(&sandbox, "Agent", json!({ "subagent_type": "general-purpose", "isolation": "worktree" })),
    )
    .is_none());
    assert!(gate_agent(&env, &gate_input(&sandbox, "Agent", json!({ "subagent_type": "Explore" }))).is_none());
    let sent = server.requests_to("/lead/gate-agent");
    assert_eq!(sent[0].json()["isolation"], "worktree");
    assert!(sent[1].json().get("isolation").is_none(), "no isolation, no field");
}

// ---- the waiter's five-minute check ---------------------------------------

/// What the fake Mnemo2's `/lead/reconcile` reports.
#[derive(Default)]
struct Board {
    workers: Vec<Value>,
    announced: Vec<(u64, String)>,
}

type SharedBoard = Arc<std::sync::Mutex<Board>>;

fn board_worker(status: &str, extra: Value) -> Value {
    let mut worker = json!({
        "id": "w1", "status": status, "turn": "1.1",
        "review_tip": null, "merge": null, "checks": [], "check_run": null,
    });
    if let (Some(map), Some(more)) = (worker.as_object_mut(), extra.as_object()) {
        map.extend(more.clone());
    }
    worker
}

fn four_passed_checks(tip: &str) -> Value {
    json!(["fmt", "clippy", "test", "build"]
        .iter()
        .map(|name| json!({ "name": name, "status": "passed", "tip": tip }))
        .collect::<Vec<_>>())
}

/// What Mnemo2 reports as the last check run it finished and recorded.
fn recorded_run(tip: &str, passed: u64, failed: u64, finished_ms: u64) -> Value {
    json!({ "tip": tip, "passed": passed, "failed": failed, "finished_ms": finished_ms })
}

fn board_with(worker: Value) -> SharedBoard {
    Arc::new(std::sync::Mutex::new(Board {
        workers: vec![worker],
        ..Board::default()
    }))
}

/// A fake Mnemo2 whose `/lead/wait` always times out and whose
/// `/lead/reconcile` answers from `board` and records `ack` keys as announced.
fn board_server(sandbox: &Sandbox, board: &SharedBoard) -> FakeServer {
    let project = sandbox.project_str();
    let board = Arc::clone(board);
    let server = FakeServer::start("tok", move |req| match req.path.as_str() {
        "/health" => health(55, Some(&project)),
        "/lead/wait" => json_reply(json!({ "notices": [], "status": "timeout" })),
        "/lead/reconcile" => {
            let mut board = board.lock().expect("board");
            let acked: Vec<String> = req.json()["ack"]
                .as_array()
                .map(|keys| keys.iter().filter_map(|key| key.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            for key in acked {
                let seq = board.announced.len() as u64 + 1;
                board.announced.push((seq, key));
            }
            json_reply(json!({
                "workers": board.workers,
                "announced": board.announced.iter().map(|(seq, key)| json!({ "seq": seq, "key": key })).collect::<Vec<_>>(),
                "seq": board.announced.len(),
            }))
        }
        _ => Reply::Status(404, String::new()),
    });
    sandbox.write_run(55, server.port, "tok", Some(&sandbox.project_str()));
    server
}

/// Change the board shortly after the waiter has taken its first snapshot.
fn change_board_soon(board: &SharedBoard, change: impl FnOnce(&mut Board) + Send + 'static) {
    let board = Arc::clone(board);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        change(&mut board.lock().expect("board"));
    });
}

/// The test-only override: re-check every 300 ms.
fn quick_env(sandbox: &Sandbox) -> Env {
    let mut env = sandbox.env();
    env.reconcile_every = Duration::from_millis(300);
    env
}

const TIP: &str = "abcdef0123456789abcdef0123456789abcdef01";

#[test]
fn the_waiter_recovers_a_missed_checks_notice() {
    let sandbox = Sandbox::new();
    let board = board_with(board_worker("completed", json!({})));
    let _server = board_server(&sandbox, &board);
    change_board_soon(&board, |board| {
        board.workers = vec![board_worker(
            "completed",
            json!({ "checks": four_passed_checks(TIP), "check_run": recorded_run(TIP, 4, 0, 1000) }),
        )];
    });
    let env = quick_env(&sandbox);
    let started = Instant::now();
    let text = wait(&env, 30, None);
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    assert_eq!(
        text,
        format!(
            "{RECOVERED_PREFIX}\nworker_id=w1 Mnemo's checks for w1 at abcdef01 finished: 4 passed, 0 failed (recovered). Merge it with team_merge."
        )
    );
    // It is marked announced, so it is shown once.
    let announced = board.lock().expect("board").announced.clone();
    assert_eq!(announced, vec![(1, "w1|checks|abcdef01".to_string())]);
}

#[test]
fn the_waiter_does_not_repeat_a_delivered_notice() {
    let sandbox = Sandbox::new();
    let board = board_with(board_worker("completed", json!({})));
    let _server = board_server(&sandbox, &board);
    // The real notice reached the lead: the change and its announcement.
    change_board_soon(&board, |board| {
        board.workers = vec![board_worker(
            "completed",
            json!({ "checks": four_passed_checks(TIP), "check_run": recorded_run(TIP, 4, 0, 1000) }),
        )];
        board.announced.push((1, "w1|checks|abcdef01".to_string()));
    });
    assert_eq!(wait(&quick_env(&sandbox), 2, None), "no events after 2 s");

    // A change recovered once is not shown again to the next waiter.
    let board = board_with(board_worker("working", json!({})));
    let _server = board_server(&sandbox, &board);
    change_board_soon(&board, |board| board.workers = vec![board_worker("failed", json!({}))]);
    let first = wait(&quick_env(&sandbox), 30, None);
    assert!(first.contains("worker_id=w1 failed (recovered)"), "{first}");
    assert_eq!(wait(&quick_env(&sandbox), 2, None), "no events after 2 s");
}

#[test]
fn a_merged_worker_gets_no_recovered_checks_notice() {
    let sandbox = Sandbox::new();
    let board = board_with(board_worker("completed", json!({})));
    let _server = board_server(&sandbox, &board);
    // The lead reviews and merges inside one waiter window: the worker is
    // merged by the next check, and no checks notice was queued for its own
    // run_checks. There is nothing left for the lead to do with them.
    change_board_soon(&board, |board| {
        board.workers = vec![board_worker(
            "merged",
            json!({ "checks": four_passed_checks(TIP), "check_run": recorded_run(TIP, 4, 0, 1000) }),
        )];
    });
    assert_eq!(wait(&quick_env(&sandbox), 2, None), "no events after 2 s");
}

#[test]
fn checks_recorded_while_working_get_no_recovered_notice() {
    let sandbox = Sandbox::new();
    let board = board_with(board_worker("working", json!({})));
    let _server = board_server(&sandbox, &board);
    // The worker's own run_checks records results mid-turn; the lead has no
    // review or merge to do with them yet.
    change_board_soon(&board, |board| {
        board.workers = vec![board_worker("working", json!({ "checks": four_passed_checks(TIP) }))];
    });
    assert_eq!(wait(&quick_env(&sandbox), 2, None), "no events after 2 s");
}

#[test]
fn checks_the_lead_recorded_get_no_recovered_notice() {
    let sandbox = Sandbox::new();
    let board = board_with(board_worker("completed", json!({})));
    let _server = board_server(&sandbox, &board);
    // The lead records passed checks with team_check while Mnemo's own run for
    // the same tip is still going: no finished run is reported, so the waiter
    // recovers nothing and marks nothing as announced.
    change_board_soon(&board, |board| {
        board.workers = vec![board_worker("completed", json!({ "checks": four_passed_checks(TIP) }))];
    });
    assert_eq!(wait(&quick_env(&sandbox), 2, None), "no events after 2 s");
    assert!(board.lock().expect("board").announced.is_empty());
}

#[test]
fn an_in_review_worker_still_gets_a_missed_checks_notice() {
    let sandbox = Sandbox::new();
    let board = board_with(board_worker("in_review", json!({})));
    let _server = board_server(&sandbox, &board);
    change_board_soon(&board, |board| {
        board.workers = vec![board_worker(
            "in_review",
            json!({ "checks": four_passed_checks(TIP), "check_run": recorded_run(TIP, 4, 0, 1000) }),
        )];
    });
    assert_eq!(
        wait(&quick_env(&sandbox), 30, None),
        format!(
            "{RECOVERED_PREFIX}\nworker_id=w1 Mnemo's checks for w1 at abcdef01 finished: 4 passed, 0 failed (recovered). Merge it with team_merge."
        )
    );
    let announced = board.lock().expect("board").announced.clone();
    assert_eq!(announced, vec![(1, "w1|checks|abcdef01".to_string())]);
}

#[test]
fn a_run_finishing_after_hand_recorded_checks_is_still_recovered() {
    let sandbox = Sandbox::new();
    let board = board_with(board_worker("completed", json!({})));
    let _server = board_server(&sandbox, &board);
    // The lead records checks by hand first: nothing is recovered for them.
    let hand = Arc::clone(&board);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        hand.lock().expect("board").workers =
            vec![board_worker("completed", json!({ "checks": four_passed_checks(TIP) }))];
        std::thread::sleep(Duration::from_millis(400));
        hand.lock().expect("board").workers = vec![board_worker(
            "completed",
            json!({ "checks": four_passed_checks(TIP), "check_run": recorded_run(TIP, 4, 0, 1000) }),
        )];
    });
    let text = wait(&quick_env(&sandbox), 30, None);
    assert_eq!(
        text,
        format!(
            "{RECOVERED_PREFIX}\nworker_id=w1 Mnemo's checks for w1 at abcdef01 finished: 4 passed, 0 failed (recovered). Merge it with team_merge."
        )
    );
    let announced = board.lock().expect("board").announced.clone();
    assert_eq!(announced, vec![(1, "w1|checks|abcdef01".to_string())]);
}

#[test]
fn a_failed_run_is_recovered_with_the_fix_as_the_next_move() {
    let sandbox = Sandbox::new();
    let board = board_with(board_worker("completed", json!({})));
    let _server = board_server(&sandbox, &board);
    change_board_soon(&board, |board| {
        board.workers = vec![board_worker(
            "completed",
            json!({ "checks": four_passed_checks(TIP), "check_run": recorded_run(TIP, 3, 1, 1000) }),
        )];
    });
    assert_eq!(
        wait(&quick_env(&sandbox), 30, None),
        format!(
            "{RECOVERED_PREFIX}\nworker_id=w1 Mnemo's checks for w1 at abcdef01 finished: 3 passed, 1 failed (recovered). Route the failures with team_route_fix."
        )
    );
}

#[test]
fn a_second_run_at_the_same_tip_is_recovered() {
    let sandbox = Sandbox::new();
    let board = board_with(board_worker(
        "completed",
        json!({ "checks": four_passed_checks(TIP), "check_run": recorded_run(TIP, 4, 0, 1000) }),
    ));
    let _server = board_server(&sandbox, &board);
    change_board_soon(&board, |board| {
        board.workers = vec![board_worker(
            "completed",
            json!({ "checks": four_passed_checks(TIP), "check_run": recorded_run(TIP, 4, 0, 2000) }),
        )];
    });
    assert_eq!(
        wait(&quick_env(&sandbox), 30, None),
        format!(
            "{RECOVERED_PREFIX}\nworker_id=w1 Mnemo's checks for w1 at abcdef01 finished: 4 passed, 0 failed (recovered). Merge it with team_merge."
        )
    );
}

#[test]
fn the_waiter_ignores_changes_that_need_no_lead_action() {
    let sandbox = Sandbox::new();
    let board = board_with(board_worker("working", json!({})));
    let _server = board_server(&sandbox, &board);
    // Activity, a review tip, a merge commit and a pause are no cause to wake
    // the lead.
    change_board_soon(&board, |board| {
        board.workers = vec![board_worker(
            "paused",
            json!({ "last_activity_ms": 99, "review_tip": TIP, "merge": TIP }),
        )];
    });
    assert_eq!(wait(&quick_env(&sandbox), 2, None), "no events after 2 s");
}
