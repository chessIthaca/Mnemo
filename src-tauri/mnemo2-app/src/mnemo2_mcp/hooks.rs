// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The Claude Code hook modes (`notices`, `gate-agent`, `hint`) and the
//! background `wait` command.
//!
//! A hook must never break the user's session: every failure here ends in "no
//! output", and no mode starts Mnemo2. Without a run file naming the caller's
//! project the hooks return before making any network call.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};

use std::collections::BTreeMap;

use crate::instance::{
    call, canonical, find_instance, find_instance_for_hook, registered_root, root_body, Env,
    Instance, HOOK_TIMEOUT,
};

/// Extra read time on top of the wait's own timeout, so the server's "no events"
/// reply wins the race against our socket timeout.
const WAIT_SLACK: Duration = Duration::from_secs(30);

/// `wait` could not find (or keep talking to) Mnemo2. The lead must not start
/// another waiter: that would loop forever while Mnemo2 is down.
pub const NOT_REACHABLE: &str = "Mnemo2 is not reachable for this project. Do not restart the waiter; call team_status once Mnemo2 is running again.";
/// The server released this lead while it was waiting.
pub const DETACHED: &str = "The Mnemo lead was detached (another session closed or Mnemo2 restarted). Call team_status before restarting the waiter.";
/// Mnemo2 runs, but the project is not open in it.
pub const NO_PROJECT: &str = "Mnemo2 has no project open for this directory. Do not restart the waiter; call team_status once the project is open in Mnemo2.";

/// Which `notices` hook is running.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoticesMode {
    /// PostToolUse: hand over (and clear) the queued notices.
    Drain,
    /// SessionStart: summary plus anything already queued.
    SessionStart,
    /// Stop: ask whether workers are running with nobody waiting.
    StopCheck,
}

#[derive(Deserialize, Default)]
struct NoticesReply {
    #[serde(default)]
    attached: bool,
    #[serde(default)]
    notices: Vec<String>,
    #[serde(default)]
    active_workers: u32,
    #[serde(default)]
    waiter_alive: bool,
    #[serde(default)]
    summary: String,
    /// Notices left queued because they did not fit [`HOOK_NOTICE_CHARS`].
    #[serde(default)]
    held: u32,
}

/// The most notice text one hook hands over. Claude Code shows a hook's
/// `additionalContext` over about 10,000 characters only as a file path and a
/// short preview, so a drained notice could reach the lead cut off (seen with
/// a 16 KB agent-launch notice). The server drains only whole notices that fit
/// and keeps the rest queued for a waiter or a Mnemo tool result, which show
/// them in full.
pub const HOOK_NOTICE_CHARS: usize = 8_000;

/// The line a hook adds when notices stayed queued because they were too long.
fn held_line(held: u32) -> String {
    format!(
        "{held} more Mnemo notice(s) are queued and too long to show here: call team_status, whose result carries them in full."
    )
}

/// The directory a hook reports: stdin `cwd`, else `CLAUDE_PROJECT_DIR`, else
/// the process cwd.
fn hook_cwd(env: &Env, input: &Value) -> PathBuf {
    input
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|cwd| !cwd.is_empty())
        .map(PathBuf::from)
        .or_else(|| env.project_dir.clone())
        .unwrap_or_else(|| env.process_cwd.clone())
}

fn parse_input(text: &str) -> Value {
    serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or(Value::Null)
}

/// True when the hook fired for a tool call made inside a subagent: Claude Code
/// adds a non-empty `agent_id` then. Those calls must not consume the lead's
/// notices or trigger its stop check.
fn from_subagent(input: &Value) -> bool {
    input
        .get("agent_id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.trim().is_empty())
}

/// The Claude Code session the hook fired for, when its input names one
/// (`session_id`). The server records it for the staking lead, so that
/// session's own hooks — and no other session's — can re-attach it after an
/// idle release.
fn hook_session(input: &Value) -> Option<&str> {
    input
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|session| !session.is_empty())
}

/// The helper path for the waiter command lines. A path that could break out
/// of the quotes falls back to the bare command name.
fn quoted_helper(env: &Env) -> String {
    let helper = env.helper.to_string_lossy();
    let usable = !helper.is_empty() && !helper.chars().any(|c| c == '"' || c.is_control());
    format!("\"{}\"", if usable { helper.as_ref() } else { "mnemo2-mcp" })
}

/// The exact waiter command lines for the Claude Code session this hook fired
/// for — Bash and PowerShell, named with `--session <id>`, so staking the
/// lead lets that session's own hooks (and no other session's) re-attach it
/// after an idle release. `None` when the input names no session: then a
/// started waiter stays anonymous, as before.
fn waiter_commands(env: &Env, input: &Value) -> Option<String> {
    Some(waiter_lines(env, Some(hook_session(input)?)))
}

/// The waiter lines: the follow form first, started once with Claude Code's
/// Monitor tool (one line per notice, it keeps running), then the background
/// command that returns after each notice as the fallback. `session` names
/// the Claude Code session in both, when known.
fn waiter_lines(env: &Env, session: Option<&str>) -> String {
    let helper = quoted_helper(env);
    let named = session.map(|session| format!(" --session {session}")).unwrap_or_default();
    format!(
        "Start it once with Claude Code's Monitor tool (one line per notice, it keeps running): \
         {helper} wait --follow{named}. Fallback without Monitor, as a background command \
         restarted after each return: Bash: {helper} wait{named} \u{2014} PowerShell: & {helper} wait{named}"
    )
}

fn notice_lines(notices: &[String]) -> String {
    let lines: Vec<String> = notices.iter().map(|notice| format!("- {notice}")).collect();
    format!("Mnemo notices:\n{}", lines.join("\n"))
}

fn hook_output(event: &str, context: &str) -> String {
    json!({
        "hookSpecificOutput": {
            "hookEventName": event,
            "additionalContext": context,
        }
    })
    .to_string()
}

/// `notices --drain | --session-start | --stop-check`: the JSON to print, if any.
pub fn notices(env: &Env, mode: NoticesMode, stdin_text: &str) -> Option<String> {
    let input = parse_input(stdin_text);
    let stop_hook_active = input
        .get("stop_hook_active")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if mode == NoticesMode::StopCheck && stop_hook_active {
        return None;
    }
    // A subagent's tool calls are not the lead's: leave its notices queued.
    // A PostToolUse one in the lead's own session only says the lead is
    // still there (it sits in a foreground Agent call), so it does not idle
    // out; the server counts it only for the session that staked the lead.
    if mode != NoticesMode::SessionStart && from_subagent(&input) {
        if mode == NoticesMode::Drain {
            if let Some(session) = hook_session(&input) {
                if let Some(instance) = find_instance_for_hook(env, &hook_cwd(env, &input)) {
                    let body = json!({ "root": instance.root, "mode": "presence", "session": session });
                    let _ = call(&instance, "/lead/notices", &body, HOOK_TIMEOUT);
                }
            }
        }
        return None;
    }
    let instance = find_instance_for_hook(env, &hook_cwd(env, &input))?;
    let wire_mode = if mode == NoticesMode::StopCheck {
        "peek"
    } else {
        "drain"
    };
    // Name the session when Claude Code does: the server re-attaches an
    // idle-released lead only for the session that staked it.
    let mut body = json!({ "root": instance.root, "mode": wire_mode });
    if mode != NoticesMode::StopCheck {
        body["max_chars"] = json!(HOOK_NOTICE_CHARS);
    }
    if mode == NoticesMode::SessionStart {
        // Only a real SessionStart pays for the knowledge map (plan 373dec00
        // step 6); a PostToolUse drain carries the same "drain" mode.
        body["session_start"] = json!(true);
    }
    if let Some(session) = hook_session(&input) {
        body["session"] = json!(session);
    }
    let reply = call(&instance, "/lead/notices", &body, HOOK_TIMEOUT)?;
    let mut reply: NoticesReply = serde_json::from_value(reply).ok()?;
    // The server counts a waiter only while its long-poll is open; a follow
    // waiter between two polls (printing a notice, riding out a restart) is
    // still running, and its marker says so.
    if !reply.waiter_alive && mode != NoticesMode::SessionStart {
        reply.waiter_alive = follow_waiter_running(env, &instance.root, hook_session(&input));
    }
    match mode {
        NoticesMode::Drain => {
            if reply.notices.is_empty() && reply.held == 0 {
                return None;
            }
            let mut context = if reply.notices.is_empty() {
                held_line(reply.held)
            } else if reply.held > 0 {
                format!("{}\n\n{}", notice_lines(&reply.notices), held_line(reply.held))
            } else {
                notice_lines(&reply.notices)
            };
            // Workers are running and no waiter: the session may have
            // compacted away the waiter command it was taught — repeat it, so
            // a waiter named for this session keeps the claim re-attachable.
            if reply.attached && reply.active_workers > 0 && !reply.waiter_alive {
                if let Some(commands) = waiter_commands(env, &input) {
                    context.push_str(&format!(
                        "\n\n{} Mnemo worker(s) are still running and no waiter is active. \
                         Start one so you are woken when one reports. {commands}",
                        reply.active_workers,
                    ));
                }
            }
            Some(hook_output("PostToolUse", &context))
        }
        // The server fills the summary whenever the root is its open project:
        // SessionStart can run before MCP `initialize` attaches the lead.
        NoticesMode::SessionStart => {
            let mut context = reply.summary.trim().to_string();
            if !reply.notices.is_empty() {
                if !context.is_empty() {
                    context.push_str("\n\n");
                }
                context.push_str(&notice_lines(&reply.notices));
            }
            if reply.held > 0 {
                if !context.is_empty() {
                    context.push_str("\n\n");
                }
                context.push_str(&held_line(reply.held));
            }
            // Teach the session its own waiter command up front: the MCP
            // instructions and the skill cannot name the session, and an
            // unnamed claim cannot come back through its hooks after an
            // idle release.
            if let Some(commands) = waiter_commands(env, &input) {
                if !context.is_empty() {
                    context.push_str("\n\n");
                }
                context.push_str(
                    "Whenever you start a Mnemo waiter, use these commands (they name your Claude Code session, so your own hooks can re-attach you after an idle release). ",
                );
                context.push_str(&commands);
            }
            if context.is_empty() {
                return None;
            }
            Some(hook_output("SessionStart", &context))
        }
        NoticesMode::StopCheck => {
            if !reply.attached || reply.active_workers == 0 || reply.waiter_alive {
                return None;
            }
            // Name this session in the command (the Stop hook knows it; the
            // session itself does not): staking the lead with its session is
            // what lets its own hooks re-attach it after an idle release.
            let commands = waiter_lines(env, hook_session(&input));
            Some(
                json!({
                    "decision": "block",
                    "reason": format!(
                        "{} Mnemo worker(s) are still running and no waiter is active. \
                         Start one so you are woken when one reports. {commands}",
                        reply.active_workers,
                    ),
                })
                .to_string(),
            )
        }
    }
}

/// The most of an Agent prompt the gate sends: it only looks for the waiting
/// worker's checkout in it, so a huge prompt need not cross the socket (plan
/// 1b038bb3 decision 3).
const GATE_PROMPT_BYTES: usize = 64 * 1024;

/// `prompt` cut to [`GATE_PROMPT_BYTES`] on a character boundary.
fn capped_prompt(prompt: &str) -> &str {
    if prompt.len() <= GATE_PROMPT_BYTES {
        return prompt;
    }
    let mut end = GATE_PROMPT_BYTES;
    while !prompt.is_char_boundary(end) {
        end -= 1;
    }
    &prompt[..end]
}

/// `gate-agent`: the PreToolUse decision for an agent call — allow one Mnemo
/// decided on without a prompt, deny a launch the lead must relaunch, or ask
/// the user.
pub fn gate_agent(env: &Env, stdin_text: &str) -> Option<String> {
    let input = parse_input(stdin_text);
    let tool_name = input.get("tool_name").and_then(Value::as_str).unwrap_or("");
    let subagent_type = input
        .pointer("/tool_input/subagent_type")
        .and_then(Value::as_str)
        .filter(|kind| !kind.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match tool_name {
            // An agent call without a type runs the general-purpose agent.
            "" | "Agent" | "Task" => "general-purpose".to_string(),
            other => other.to_string(),
        });
    let instance = find_instance_for_hook(env, &hook_cwd(env, &input))?;
    let mut body = json!({ "root": instance.root, "subagent_type": subagent_type });
    // The gate wants agent workers launched with worktree isolation.
    if let Some(isolation) = input.pointer("/tool_input/isolation").and_then(Value::as_str) {
        body["isolation"] = json!(isolation);
    }
    // It allows a launch whose prompt names the waiting worker's checkout, so
    // it reads the prompt too (plan 1b038bb3 decision 3).
    if let Some(prompt) = input.pointer("/tool_input/prompt").and_then(Value::as_str) {
        body["prompt"] = json!(capped_prompt(prompt));
    }
    let reply = call(&instance, "/lead/gate-agent", &body, HOOK_TIMEOUT)?;
    let permission = match reply.get("decision").and_then(Value::as_str) {
        // Only an allow Mnemo marked as auto-approvable — a launch for its own
        // agent worker — skips Claude Code's permission prompt; every other
        // allow leaves the decision to Claude Code's own rules (plan 1b038bb3
        // decision 2).
        Some("allow") if reply.get("auto_approve").and_then(Value::as_bool) == Some(true) => {
            "allow"
        }
        Some("allow") => return None,
        Some("ask") => "ask",
        Some("deny") => "deny",
        _ => return None,
    };
    let fallback = if permission == "ask" {
        "Mnemo's workers should do this work; Claude Code's own agents need your OK."
    } else {
        "Mnemo decided this agent call."
    };
    let reason = reply
        .get("reason")
        .and_then(Value::as_str)
        .filter(|reason| !reason.is_empty())
        .unwrap_or(fallback);
    Some(
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": permission,
                "permissionDecisionReason": reason,
            }
        })
        .to_string(),
    )
}

// ---- worktree-create / worktree-remove ---------------------------------------

/// How long the worktree claim may take: Mnemo2 registers the agent and
/// saves its ledger before it answers.
const CLAIM_TIMEOUT: Duration = Duration::from_secs(30);

/// A worktree name Claude Code hands the hook: letters, digits, '.', '-'
/// and '_', and never a path.
fn valid_worktree_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// `git <args>` in `dir`, its trimmed stdout on success.
fn git_in(dir: &std::path::Path, args: &[&str]) -> Result<String, String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| format!("could not run git: {error}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// The folder of the repository `cwd` belongs to (its main checkout, also
/// when `cwd` is inside a linked worktree).
fn repo_root(cwd: &std::path::Path) -> Result<PathBuf, String> {
    let common = git_in(cwd, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let common = PathBuf::from(common);
    common
        .parent()
        .map(std::path::Path::to_path_buf)
        .ok_or_else(|| format!("{} has no parent folder", common.display()))
}

/// The worktree Claude Code makes itself for an isolated agent named `name`:
/// `<repo>/.claude/worktrees/<name>` on a new branch `worktree-<name>` from
/// HEAD, or that folder as it is when a worktree of that name already exists.
fn plain_worktree(cwd: &std::path::Path, name: &str) -> Result<PathBuf, String> {
    let root = repo_root(cwd)?;
    let dir = root.join(".claude").join("worktrees").join(name);
    if dir.join(".git").exists() {
        return Ok(dir);
    }
    let dir_text = dir.to_string_lossy().into_owned();
    let branch = format!("worktree-{name}");
    if git_in(&root, &["worktree", "add", "-b", &branch, &dir_text, "HEAD"]).is_err() {
        // The branch can outlive an earlier folder of the same name.
        git_in(&root, &["worktree", "add", &dir_text, &branch])?;
    }
    Ok(dir)
}

/// The git check Claude Code runs on the folder a WorktreeCreate hook
/// answers, and on its protected main checkout, before it adopts the folder
/// as an isolation worktree (Claude Code 2.1.330: `rev-parse` with these
/// flags and a hard 2000 ms limit; a failure or a timeout refuses the launch
/// with "git could not be run to resolve it" or "the protected checkout ...
/// has git metadata that could not be resolved").
const CLAUDE_CODE_GIT_CHECK: [&str; 4] =
    ["rev-parse", "--absolute-git-dir", "--show-toplevel", "--git-common-dir"];

/// The hook answers once that check passes in every folder in under this:
/// half of Claude Code's 2 s limit, so its own run right after still fits
/// while git is slow to start under load (bug 471525a2: about 2 s per git
/// start on a busy machine).
const GIT_FAST_ENOUGH: Duration = Duration::from_millis(1000);

/// How long the hook waits for git to settle before it answers anyway. With
/// [`CLAIM_TIMEOUT`] it stays inside the hook's 60 s timeout (hooks.json).
const GIT_READY_BUDGET: Duration = Duration::from_secs(20);

/// The pause between two rounds of the check.
const GIT_READY_PAUSE: Duration = Duration::from_millis(250);

/// One check may take this long before it is stopped and counted as slow.
const GIT_CHECK_LIMIT: Duration = Duration::from_secs(5);

/// Claude Code's check in `dir`: how long it took, or why it failed. A run
/// that outlasts [`GIT_CHECK_LIMIT`] is stopped and fails.
fn claude_code_git_check(dir: &std::path::Path) -> Result<Duration, String> {
    let started = Instant::now();
    let mut child = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(CLAUDE_CODE_GIT_CHECK)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not run git: {error}"))?;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() >= GIT_CHECK_LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "git rev-parse in {} took over {} s",
                    dir.display(),
                    GIT_CHECK_LIMIT.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => return Err(format!("could not wait for git: {error}")),
        }
    }
    let elapsed = started.elapsed();
    let output = child
        .wait_with_output()
        .map_err(|error| format!("could not read git: {error}"))?;
    if output.status.success() {
        Ok(elapsed)
    } else {
        Err(format!(
            "git rev-parse in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Wait until `probe` passes in every one of `dirs` in under
/// [`GIT_FAST_ENOUGH`] within one round, pausing `pause` between rounds.
/// After `budget` the last reason it was not ready is the error.
fn await_git_ready(
    dirs: &[&std::path::Path],
    budget: Duration,
    pause: Duration,
    probe: &mut dyn FnMut(&std::path::Path) -> Result<Duration, String>,
) -> Result<(), String> {
    let started = Instant::now();
    loop {
        let mut problem = None;
        for dir in dirs {
            match probe(dir) {
                Ok(took) if took < GIT_FAST_ENOUGH => {}
                Ok(took) => {
                    problem = Some(format!(
                        "git rev-parse in {} took {} ms",
                        dir.display(),
                        took.as_millis()
                    ));
                    break;
                }
                Err(error) => {
                    problem = Some(error);
                    break;
                }
            }
        }
        let Some(problem) = problem else {
            return Ok(());
        };
        if started.elapsed() >= budget {
            return Err(problem);
        }
        std::thread::sleep(pause);
    }
}

/// Hold the answer `worktree` until Claude Code's own git check will pass in
/// it and in the main checkout of the lead's `cwd` (bug 471525a2): a pool
/// still being provisioned, or git slowed down by other work, would get the
/// launch refused. After [`GIT_READY_BUDGET`] the folder is answered anyway,
/// with the reason on stderr: Claude Code may still manage, and failing the
/// hook would fail the launch for sure.
fn settle_for_claude_code(cwd: &std::path::Path, worktree: &str) {
    let worktree = std::path::Path::new(worktree);
    let main = repo_root(cwd).ok();
    let mut dirs = vec![worktree];
    if let Some(main) = main.as_deref() {
        if main != worktree {
            dirs.push(main);
        }
    }
    if let Err(problem) = await_git_ready(
        &dirs,
        GIT_READY_BUDGET,
        GIT_READY_PAUSE,
        &mut claude_code_git_check,
    ) {
        eprintln!(
            "mnemo2-mcp: answering {} although git is not ready for Claude Code's check: {problem}",
            worktree.display()
        );
    }
}

/// `worktree-create` (plan 4d920eec decisions 1-2): the folder for an agent
/// Claude Code starts with isolation "worktree", printed as the hook's last
/// stdout line. While Claude Code leads a Mnemo project and an agent worker
/// waits for its agent, Mnemo2 answers with that worker's warm pool checkout;
/// otherwise the agent is not Mnemo work and gets the worktree Claude Code
/// would make itself. Unlike the other hooks this one must answer: an error
/// fails the agent's start, with the reason on stderr.
pub fn worktree_create(env: &Env, stdin_text: &str) -> Result<String, String> {
    let input = parse_input(stdin_text);
    let cwd = hook_cwd(env, &input);
    let name = input
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !valid_worktree_name(name) {
        return Err(format!("unusable worktree name '{name}'"));
    }
    if let Some(instance) = find_instance_for_hook(env, &cwd) {
        let reply = call(
            &instance,
            "/lead/worktree-claim",
            &json!({
                "root": instance.root,
                "name": name,
                "transcript_path": input.get("transcript_path").and_then(Value::as_str),
            }),
            CLAIM_TIMEOUT,
        )
        .ok_or_else(|| "Mnemo2 did not answer the worktree claim".to_string())?;
        if let Some(worktree) = reply.get("worktree").and_then(Value::as_str) {
            settle_for_claude_code(&cwd, worktree);
            return Ok(worktree.to_string());
        }
        if let Some(error) = reply.get("error").and_then(Value::as_str) {
            return Err(error.to_string());
        }
    }
    let plain = plain_worktree(&cwd, name)?.to_string_lossy().into_owned();
    settle_for_claude_code(&cwd, &plain);
    Ok(plain)
}

/// `worktree-remove`: removes a worktree [`worktree_create`] made the plain
/// way (under `<repo>/.claude/worktrees/`) and its `worktree-<name>` branch.
/// Any other folder, a Mnemo pool above all, is left alone: Mnemo releases
/// its pools itself, keeping their build caches.
pub fn worktree_remove(env: &Env, stdin_text: &str) -> Result<(), String> {
    let input = parse_input(stdin_text);
    let Some(path) = input.get("worktree_path").and_then(Value::as_str) else {
        return Ok(());
    };
    let path = PathBuf::from(path);
    let Ok(root) = repo_root(&hook_cwd(env, &input)) else {
        return Ok(());
    };
    let plain = root.join(".claude").join("worktrees");
    let (Ok(plain), Ok(target)) = (plain.canonicalize(), path.canonicalize()) else {
        return Ok(());
    };
    if target.parent() != Some(plain.as_path()) {
        return Ok(());
    }
    let Some(name) = target.file_name().and_then(|name| name.to_str()) else {
        return Ok(());
    };
    git_in(&root, &["worktree", "remove", "--force", &path.to_string_lossy()])?;
    let _ = git_in(&root, &["branch", "-D", &format!("worktree-{name}")]);
    Ok(())
}

// ---- hint --pre-search -----------------------------------------------------

/// The names Claude Code lists the plugin's Mnemo tools under (the skills use
/// the short ones). A hint names the full one so `ToolSearch` can load it.
const MCP_TOOL_PREFIX: &str = "mcp__plugin_mnemo_mnemo__";

/// Where Mnemo keeps the project's knowledge records.
const KNOWLEDGE_DIR: &str = ".coding/knowledge";

/// The typed titles Mnemo writes on knowledge records: a search for one of
/// them asks about project history, which `memory_search` answers better.
const KNOWLEDGE_PREFIXES: [&str; 6] = ["SPEC:", "DECISION:", "BUG:", "HOW:", "PLAN:", "REVIEW:"];

/// The declaration keywords that turn a name into a symbol search (`fn X`).
const DECLARATION_KEYWORDS: [&str; 14] = [
    "fn", "struct", "enum", "trait", "impl", "type", "mod", "const", "static", "def", "class",
    "func", "function", "interface",
];

/// Where a hinted search came from: the hint names the call it rides on, and a
/// shell search must not be told that a Grep tool call still runs.
#[derive(Clone, Copy)]
enum Source {
    /// A Grep or Glob tool call.
    Tool,
    /// A `grep`, `rg`, `git grep`, `findstr` or `Select-String` in a shell.
    Shell,
}

/// The hint a search earns: which Mnemo tool answers it better, and the call to
/// make.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Hint {
    /// A code identifier: the code graph and the content index know it.
    Code(String),
    /// A project-knowledge lookup: the memory store knows it, with the query
    /// to ask when the pattern names one.
    Memory(Option<String>),
}

impl Hint {
    /// The `additionalContext` text. It never says the search was wrong: the
    /// call always runs, and the hint only names the better tool and how to
    /// load it.
    fn context(&self, source: Source) -> String {
        // The search it rides on always runs; name it the way the caller made
        // it, so a shell search is told its own command still runs.
        let still = match source {
            Source::Tool => "Grep still runs.",
            Source::Shell => "The shell command still runs.",
        };
        match self {
            Hint::Code(query) => format!(
                "Mnemo answers this from its code graph: graph_search {{\"query\": \"{query}\"}} \
                 (load with ToolSearch select:{MCP_TOOL_PREFIX}graph_search) or \
                 search {{\"pattern\": \"{query}\"}} (select:{MCP_TOOL_PREFIX}search). \
                 {still}"
            ),
            Hint::Memory(Some(query)) => format!(
                "Mnemo keeps this project's decisions, bugs and how-tos: memory_search \
                 {{\"query\": \"{query}\"}} (load with ToolSearch \
                 select:{MCP_TOOL_PREFIX}memory_search). {still}"
            ),
            Hint::Memory(None) => format!(
                "Mnemo keeps this project's decisions, bugs and how-tos in {KNOWLEDGE_DIR}/: \
                 memory_search (load with ToolSearch select:{MCP_TOOL_PREFIX}memory_search) \
                 recalls them. {still}"
            ),
        }
    }
}

/// True when `text` asks for a typed knowledge record (`DECISION: …`).
fn is_knowledge(text: &str) -> bool {
    let upper = text.to_uppercase();
    KNOWLEDGE_PREFIXES.iter().any(|prefix| upper.starts_with(prefix))
}

/// True when `text` points into Mnemo's knowledge folder.
fn is_knowledge_path(text: &str) -> bool {
    text.replace('\\', "/").to_lowercase().contains(KNOWLEDGE_DIR)
}

/// What to ask `memory_search` for: the words after a typed prefix, when they
/// are words and not a path or a glob.
fn knowledge_query(pattern: &str) -> Option<String> {
    let mut rest = pattern.trim();
    if is_knowledge(rest) {
        rest = rest.split_once(':').map(|(_, after)| after).unwrap_or("").trim();
    }
    let usable = !rest.is_empty()
        && !is_knowledge_path(rest)
        && !rest.chars().any(|c| {
            matches!(
                c,
                '/' | '\\' | '*' | '?' | '"' | '^' | '$' | '|' | '(' | ')' | '[' | ']'
            )
        });
    usable.then(|| rest.to_string())
}

/// True when a bare token looks like a code identifier rather than a word:
/// snake_case (`attach_lead`) or CamelCase (`TeamManager`, `HTTPClient`). A
/// single lower-case word ("cache") stays with Grep.
fn is_identifier(token: &str) -> bool {
    if token.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
        return false;
    }
    token.contains('_')
        || token
            .chars()
            .zip(token.chars().skip(1))
            .any(|(lower, upper)| lower.is_lowercase() && upper.is_uppercase())
}

/// The name to look up for a single-token pattern: `Type::member` asks for
/// `member`, and a bare word only counts when it looks like an identifier.
fn single_name(token: &str) -> Option<String> {
    if let Some((_, member)) = token.rsplit_once("::") {
        return (!member.is_empty()).then(|| member.to_string());
    }
    is_identifier(token).then(|| token.to_string())
}

/// True when `word` is a declaration keyword (`fn X`, `struct X`).
fn is_declaration_keyword(word: &str) -> bool {
    DECLARATION_KEYWORDS.contains(&word.to_ascii_lowercase().as_str())
}

/// The hint one search earns, from the pattern it looks for and the path it
/// searches: `None` when the pattern is ordinary text, a regex, a path or a
/// file glob — exactly what Grep and Glob are for.
fn classify(pattern: &str, path: &str) -> Option<Hint> {
    let pattern = pattern.trim();
    // A typed title (`DECISION: …`) or a search inside the knowledge folder
    // asks about project history, whether the pattern or the path says so.
    if is_knowledge(pattern) || is_knowledge_path(pattern) || is_knowledge_path(path) {
        return Some(Hint::Memory(knowledge_query(pattern)));
    }
    // `X()` and `X(` name a call: the parentheses are not part of the name.
    let text = pattern.trim_end_matches("()").trim_end_matches('(');
    // Regexes and paths cannot name a symbol, and Mnemo's search takes plain
    // patterns, not regular expressions.
    if !text
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ':' | ' '))
    {
        return None;
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    match words.as_slice() {
        [word] => Some(Hint::Code(single_name(word)?)),
        [keyword, word] if is_declaration_keyword(keyword) && is_identifier(word) => {
            Some(Hint::Code((*word).to_string()))
        }
        // Plain prose ("how does eviction work") stays with Grep.
        _ => None,
    }
}

/// The hint one tool call earns and where the search came from; `None` for
/// every other tool, and for a shell command that is not a confident file
/// search.
///
/// Grep and Glob carry the pattern and the path in their own input. A Bash or
/// PowerShell call is read out of its command line instead: a `grep`, `rg`,
/// `git grep`, `findstr` or `Select-String` that searches files earns the same
/// hint, and one that only filters another command's output stays silent.
fn search_hint(input: &Value) -> Option<(Hint, Source)> {
    let tool_input = input.get("tool_input").filter(|value| value.is_object())?;
    match input.get("tool_name").and_then(Value::as_str)? {
        "Grep" | "Glob" => {
            let pattern = tool_input.get("pattern").and_then(Value::as_str).unwrap_or("");
            let path = tool_input.get("path").and_then(Value::as_str).unwrap_or("");
            classify(pattern, path).map(|hint| (hint, Source::Tool))
        }
        "Bash" | "PowerShell" => {
            let command = tool_input.get("command").and_then(Value::as_str)?;
            let (pattern, path) = shell_search(command)?;
            classify(&pattern, path.as_deref().unwrap_or("")).map(|hint| (hint, Source::Shell))
        }
        _ => None,
    }
}

// ---- shell searches --------------------------------------------------------

/// One command in a shell command line: its words with the quoting removed, and
/// whether a single pipe (`|`) fed it — a command fed by a pipe is an output
/// filter, not a file search.
struct ShellCommand {
    words: Vec<String>,
    piped: bool,
}

/// Push the word built so far onto `words` and clear it. `started` marks that a
/// word was begun, so a quoted empty word (`rg ""`) still counts.
fn end_word(word: &mut String, words: &mut Vec<String>, started: &mut bool) {
    if *started || !word.is_empty() {
        words.push(std::mem::take(word));
    }
    *started = false;
}

/// Split a shell command line into its commands, with the quoting and the
/// escapes taken out of the words. A command a single `|` fed is marked `piped`;
/// `||` starts one on the failure of the last, so it is not a pipe.
///
/// This reads a command line, it does not understand one: whatever it cannot
/// split confidently leaves words the caller then declines to read.
fn shell_commands(command: &str) -> Vec<ShellCommand> {
    let mut commands = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut piped = false;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                started = true;
                for inner in chars.by_ref() {
                    if inner == c {
                        break;
                    }
                    word.push(inner);
                }
            }
            // A backslash only escapes whitespace, quotes and itself, so a
            // Windows path keeps its separators (`src\*.rs`).
            '\\' => {
                started = true;
                match chars.peek() {
                    Some(next) if next.is_whitespace() || matches!(next, '\'' | '"' | '\\') => {
                        word.push(*next);
                        chars.next();
                    }
                    _ => word.push('\\'),
                }
            }
            c if c.is_whitespace() => end_word(&mut word, &mut words, &mut started),
            '|' => {
                end_word(&mut word, &mut words, &mut started);
                let single = chars.peek() != Some(&'|');
                if !single {
                    chars.next();
                }
                commands.push(ShellCommand { words: std::mem::take(&mut words), piped });
                piped = single;
            }
            ';' | '\n' | '&' => {
                end_word(&mut word, &mut words, &mut started);
                if c == '&' && chars.peek() == Some(&'&') {
                    chars.next();
                }
                commands.push(ShellCommand { words: std::mem::take(&mut words), piped });
                piped = false;
            }
            other => {
                started = true;
                word.push(other);
            }
        }
    }
    end_word(&mut word, &mut words, &mut started);
    if !words.is_empty() {
        commands.push(ShellCommand { words, piped });
    }
    commands
}

/// The search a shell command line makes, when it makes a confident file
/// search: the pattern it looks for and, when given, the path it searches.
/// Anything else — an output filter, a command this parser cannot read — is
/// `None`, so the hint stays silent rather than guessing.
fn shell_search(command: &str) -> Option<(String, Option<String>)> {
    shell_commands(command)
        .into_iter()
        .filter(|command| !command.piped)
        .find_map(|command| command_search(&command.words))
}

/// The search one shell command runs, when it is a `grep`, `rg`, `git grep`,
/// `findstr` or `Select-String` that reads files.
fn command_search(words: &[String]) -> Option<(String, Option<String>)> {
    let (name, args) = words.split_first()?;
    match command_name(name).as_str() {
        "grep" | "egrep" | "fgrep" => grep_search(args, GrepKind::Grep),
        "rg" => grep_search(args, GrepKind::Ripgrep),
        "findstr" => findstr_search(args),
        "select-string" | "sls" => select_string_search(args),
        "git" => match args.split_first() {
            Some((sub, rest)) if command_name(sub) == "grep" => {
                grep_search(rest, GrepKind::GitGrep)
            }
            _ => None,
        },
        _ => None,
    }
}

/// The command a word names: its base name in lower case, without a Windows
/// `.exe` suffix, so `/usr/bin/grep` and `grep.exe` both read as `grep`.
fn command_name(word: &str) -> String {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
    base.strip_suffix(".exe").unwrap_or(base.as_str()).to_string()
}

/// Which grep flavour a command runs: they differ in when they search files
/// rather than the text piped into them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GrepKind {
    /// `grep` reads stdin unless it recurses or is given a file.
    Grep,
    /// `rg` searches files by default.
    Ripgrep,
    /// `git grep` always searches the working tree or the index.
    GitGrep,
}

/// The grep options that take the next word as their value, so that value is
/// never mistaken for the pattern (`-g X`, `-t rust`, `-A 3`).
const GREP_VALUE_FLAGS: [&str; 26] = [
    "-m",
    "-A",
    "-B",
    "-C",
    "-d",
    "-g",
    "-t",
    "-T",
    "-j",
    "-M",
    "--max-count",
    "--after-context",
    "--before-context",
    "--context",
    "--include",
    "--exclude",
    "--exclude-dir",
    "--glob",
    "--type",
    "--type-not",
    "--max-depth",
    "--threads",
    "--color",
    "--colour",
    "--colors",
    "--encoding",
];

/// The grep options that put the pattern somewhere else (`-e PATTERN`,
/// `-f FILE`), so the words after them cannot be read as the pattern.
const GREP_PATTERN_FLAGS: [&str; 4] = ["-e", "-f", "--regexp", "--file"];

/// True when a short grep flag bundles `-r` or `-R` (`-rn`, `-rni`). Long
/// options are checked by name, because `--regexp` has an `r` too.
fn is_recursive_short_flag(arg: &str) -> bool {
    !arg.starts_with("--") && arg.chars().skip(1).any(|c| matches!(c, 'r' | 'R'))
}

/// The search one grep command runs: its pattern and, when given, its first
/// path. `None` when the pattern cannot be read confidently, or when grep
/// reads stdin rather than files.
fn grep_search(args: &[String], kind: GrepKind) -> Option<(String, Option<String>)> {
    let mut pattern: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut recursive = false;
    let mut options_done = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        index += 1;
        if !options_done && arg == "--" {
            options_done = true;
            continue;
        }
        if !options_done && arg.starts_with('-') && arg.len() > 1 {
            let name = arg.split('=').next().unwrap_or(arg);
            // `-r` replaces in rg but recurses in grep, and `-e`/`-f` move the
            // pattern out of reach: none of that can be read confidently.
            if GREP_PATTERN_FLAGS.contains(&name)
                || (kind == GrepKind::Ripgrep && (arg == "-r" || arg.starts_with("--replace")))
            {
                return None;
            }
            recursive |= arg.starts_with("--recursive")
                || arg.starts_with("--dereference-recursive")
                || is_recursive_short_flag(arg);
            let lower = name.to_ascii_lowercase();
            if !arg.contains('=') && GREP_VALUE_FLAGS.contains(&lower.as_str()) {
                index += 1; // the flag's value is not the pattern
            }
            continue;
        }
        if pattern.is_none() {
            pattern = Some(arg.clone());
        } else {
            paths.push(arg.clone());
        }
    }
    // grep reads what is piped into it unless it recurses or is given a file;
    // rg and git grep search files on their own.
    let searches_files = kind != GrepKind::Grep || recursive || !paths.is_empty();
    if !searches_files {
        return None;
    }
    Some((pattern?, paths.first().cloned()))
}

/// The `findstr` search: it reads stdin unless it is given files, and its
/// `/C`, `/F` and `/G` switches keep the pattern or the file list inside the
/// switch.
fn findstr_search(args: &[String]) -> Option<(String, Option<String>)> {
    let mut pattern: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();
    for arg in args {
        if let Some(switch) = arg.strip_prefix('/') {
            if matches!(switch.chars().next(), Some('C' | 'F' | 'G')) {
                return None;
            }
            continue;
        }
        if pattern.is_none() {
            pattern = Some(arg.clone());
        } else {
            paths.push(arg.clone());
        }
    }
    Some((pattern?, Some(paths.first()?.clone())))
}

/// The `Select-String` parameters that take the word after them.
const SELECT_STRING_VALUE_PARAMS: [&str; 8] = [
    "pattern",
    "path",
    "literalpath",
    "include",
    "exclude",
    "context",
    "encoding",
    "inputobject",
];

/// The `Select-String` parameters that are switches of their own.
const SELECT_STRING_SWITCHES: [&str; 7] = [
    "casesensitive",
    "notmatch",
    "simplematch",
    "allmatches",
    "list",
    "quiet",
    "raw",
];

/// The `Select-String` search: it reads the pipeline unless it is given a path,
/// so the pattern is the `-Pattern` value (or the first positional word) and
/// the path is its `-Path` value (or the next positional word).
fn select_string_search(args: &[String]) -> Option<(String, Option<String>)> {
    let mut pattern: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        index += 1;
        // A positional word: the pattern first, then the paths.
        let Some(parameter) = arg.strip_prefix('-') else {
            if pattern.is_none() {
                pattern = Some(arg.clone());
            } else {
                paths.push(arg.clone());
            }
            continue;
        };
        // `-Pattern Foo` and `-Pattern:Foo` spell the same parameter.
        let (name, inline) = match parameter.split_once(':') {
            Some((name, value)) => (name.to_ascii_lowercase(), Some(value.to_string())),
            None => (parameter.to_ascii_lowercase(), None),
        };
        if SELECT_STRING_SWITCHES.contains(&name.as_str()) {
            continue;
        }
        if !SELECT_STRING_VALUE_PARAMS.contains(&name.as_str()) {
            // An unknown parameter may take the next word with it, so nothing
            // after it can be read confidently.
            return None;
        }
        let value = match inline {
            Some(value) => value,
            None => {
                let value = args.get(index)?.clone();
                index += 1;
                value
            }
        };
        match name.as_str() {
            "pattern" => pattern = Some(value),
            "path" | "literalpath" => paths.push(value),
            _ => {}
        }
    }
    Some((pattern?, Some(paths.first()?.clone())))
}

// ---- lead_run hint for long builds and test runs ----------------------------

/// The long build and test commands the hint suggests `lead_run` for: a shell
/// command line starting with one of them (at a word boundary) is a run the
/// lead wants to watch live in the Mnemo output pane.
const LONG_COMMANDS: [&str; 15] = [
    "cargo test",
    "cargo build",
    "cargo clippy",
    "cargo nextest",
    "npm test",
    "npm run build",
    "npm run check",
    "npx vitest",
    "dotnet test",
    "dotnet build",
    "pytest",
    "go test",
    "gradle",
    "./gradlew",
    "mvn",
];

/// The command a shell line runs, with a leading `cd <dir> &&` or `cd <dir>;`
/// prefix skipped: that prefix only names the folder, the long command is what
/// follows it. A line without such a prefix is returned trimmed.
fn command_after_cd(command: &str) -> &str {
    let trimmed = command.trim();
    let Some(after_cd) = trimmed.strip_prefix("cd ") else {
        return trimmed;
    };
    let mut quote: Option<char> = None;
    let mut chars = after_cd.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == ';' => return after_cd[index + 1..].trim(),
            None if c == '&' && chars.peek().is_some_and(|(_, next)| *next == '&') => {
                return after_cd[index + 2..].trim();
            }
            None => {}
        }
    }
    trimmed
}

/// True when `command` starts with one of [`LONG_COMMANDS`] at a word
/// boundary: `npm run build` matches, `npm run build:mnemo2` does not.
fn is_long_command(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    LONG_COMMANDS.iter().any(|prefix| {
        lower
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    })
}

/// True when `cwd` lies inside a `.worktrees` folder below the registered
/// project `root`: a worker's or an agent's checkout, never the lead's own
/// tree. Only the folder inside the project counts, so a project that happens
/// to sit in a `.worktrees` folder of another repository still works.
fn in_worktrees(cwd: &Path, root: &Path) -> bool {
    let depth = canonical(root).components().count();
    canonical(cwd)
        .components()
        .skip(depth)
        .any(|part| part.as_os_str().to_string_lossy().eq_ignore_ascii_case(".worktrees"))
}

/// The `additionalContext` a long build or test command earns: it names
/// `lead_run` with the command to pass and where the allow-list lives. The
/// shell command still runs.
fn lead_run_context(command: &str) -> String {
    let quoted = serde_json::to_string(command).unwrap_or_else(|_| format!("\"{command}\""));
    format!(
        "Mnemo can run this for you so its live output shows in the Claude Code Mnemo output \
         pane: lead_run {{\"command\": {quoted}}}. lead_run takes only exact commands listed in \
         .coding/checks.toml commands or [lead_run] commands. The shell command still runs."
    )
}

/// The `hint --pre-search` context that suggests `lead_run` for a long build or
/// test command run through Bash or PowerShell in the lead's own checkout.
///
/// Silent for every other tool and command, for a command line that pipes one
/// command into another, and inside a `.worktrees` checkout (a worker's or an
/// agent's), where the caller is not the lead.
fn long_command_hint(input: &Value, cwd: &Path, root: &Path) -> Option<String> {
    let tool_input = input.get("tool_input").filter(|value| value.is_object())?;
    if !matches!(
        input.get("tool_name").and_then(Value::as_str)?,
        "Bash" | "PowerShell"
    ) {
        return None;
    }
    let command = tool_input.get("command").and_then(Value::as_str)?.trim();
    let long = command_after_cd(command);
    if !is_long_command(long) {
        return None;
    }
    // A pipe feeds the long command's output to a filter: that is not the
    // plain long command `lead_run` takes.
    if shell_commands(long).iter().any(|part| part.piped) {
        return None;
    }
    if in_worktrees(cwd, root) {
        return None;
    }
    Some(lead_run_context(command))
}

/// `hint --pre-search`: the PreToolUse context that points a Grep, Glob or
/// shell file search at the Mnemo tool that answers it better, or suggests
/// `lead_run` for a long build or test command in the lead's own checkout.
///
/// Silent outside a registered project, for ordinary text, regexes and paths,
/// for a shell command that only filters another command's output, for
/// ordinary shell commands, and for every other tool. It never blocks and
/// never sets a permission decision: the call it rides on always runs.
pub fn hint(env: &Env, stdin_text: &str) -> Option<String> {
    let input = parse_input(stdin_text);
    let cwd = hook_cwd(env, &input);
    // Registration is the whole check: no `/health` probe, so a hint costs one
    // file read and never delays the call it rides on.
    let root = registered_root(env, &cwd).ok().flatten()?;
    // A call earns at most one hint: a search the code graph answers better
    // wins over the lead_run suggestion.
    let context = match search_hint(&input) {
        Some((found, source)) => found.context(source),
        None => long_command_hint(&input, &cwd, Path::new(&root))?,
    };
    Some(hook_output("PreToolUse", &context))
}

/// The instance `wait` should listen to: the process cwd first, then
/// `CLAUDE_PROJECT_DIR`.
fn wait_instance(env: &Env) -> Option<Instance> {
    find_instance(env, &env.process_cwd).or_else(|| {
        env.project_dir
            .as_ref()
            .and_then(|dir| find_instance(env, dir))
    })
}

/// The notices in a `/lead/wait` reply.
fn reply_notices(reply: &Value) -> Vec<String> {
    reply
        .get("notices")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|notice| notice.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The first line of what the waiter's own check returns.
pub const RECOVERED_PREFIX: &str =
    "[TeamManager notice — not the human] (recovered by the waiter's 5-minute check)";

/// The check names that record a regression proof or a mutation check; not
/// the project's own commands.
const PROOF_CHECK: &str = "regression test fails without the fix";
const MUTATION_CHECK_PREFIX: &str = "mutation:";

/// `/lead/reconcile`: the workers' state and what the notices announced, and
/// `ack` keys to record as announced. Read-only otherwise. `None` when no
/// instance answers.
fn fetch_reconcile(env: &Env, ack: &[String]) -> Option<Value> {
    let instance = wait_instance(env)?;
    let mut body = root_body(&instance);
    if !ack.is_empty() {
        body["ack"] = json!(ack);
    }
    call(&instance, "/lead/reconcile", &body, HOOK_TIMEOUT)
}

/// One read of the workers, and the announcements known when it was taken.
struct Baseline {
    workers: Vec<Value>,
    /// Newest announcement number seen.
    seq: u64,
    /// Every announcement kept, `(seq, key)`.
    announced: Vec<(u64, String)>,
}

impl Baseline {
    fn parse(reply: &Value) -> Option<Self> {
        let workers = reply.get("workers")?.as_array()?.clone();
        let announced = reply
            .get("announced")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|entry| {
                        Some((entry.get("seq")?.as_u64()?, entry.get("key")?.as_str()?.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            workers,
            seq: reply.get("seq").and_then(Value::as_u64).unwrap_or(0),
            announced,
        })
    }

    fn worker(&self, id: &str) -> Option<&Value> {
        self.workers
            .iter()
            .find(|worker| worker.get("id").and_then(Value::as_str) == Some(id))
    }
}

/// A change the lead must act on that no notice announced.
struct Recovered {
    line: String,
    /// What to record as announced once shown.
    key: String,
}

/// The latest result per command of the project's own checks at `tip`.
fn results_at(worker: Option<&Value>, tip: &str) -> BTreeMap<String, String> {
    let mut results = BTreeMap::new();
    for check in worker
        .and_then(|worker| worker.get("checks"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (Some(name), Some(status)) = (
            check.get("name").and_then(Value::as_str),
            check.get("status").and_then(Value::as_str),
        ) else {
            continue;
        };
        if check.get("tip").and_then(Value::as_str) == Some(tip) && !is_proof_check(name) {
            results.insert(name.to_string(), status.to_string());
        }
    }
    results
}

fn is_proof_check(name: &str) -> bool {
    name == PROOF_CHECK || name.starts_with(MUTATION_CHECK_PREFIX)
}

fn short_tip(tip: &str) -> &str {
    tip.get(..8).unwrap_or(tip)
}

/// Whether the lead still acts on a worker's check results in this status.
///
/// A worker's own `run_checks` records its checks during its turn, with no
/// "checks" notice queued for them, so recovering a finished run is the safety
/// net for a lead that missed it. That is only useful while the lead still has
/// something to do with the result — reviewing and merging (`completed`,
/// `in_review`). A merged (or merging, or still working) worker needs no
/// checks or proof line.
fn acts_on_check_results(status: &str) -> bool {
    matches!(status, "completed" | "in_review")
}

/// What changed between two reads that the lead must act on (a worker became
/// completed, failed or interrupted; a check run on a tip finished; a
/// regression proof finished) and that no notice added since `before`
/// announced. Anything else (activity, tokens, the review) is ignored.
fn recover_changes(before: &Baseline, now: &Baseline) -> Vec<Recovered> {
    let announced: Vec<&str> = now
        .announced
        .iter()
        .filter(|(seq, _)| *seq > before.seq)
        .map(|(_, key)| key.as_str())
        .collect();
    let covered = |prefix: String| announced.iter().any(|key| key.starts_with(&prefix));
    let mut found = Vec::new();
    for worker in &now.workers {
        let Some(id) = worker.get("id").and_then(Value::as_str) else {
            continue;
        };
        let old = before.worker(id);
        let status = |worker: Option<&Value>| {
            worker
                .and_then(|worker| worker.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let (old_status, new_status) = (status(old), status(Some(worker)));
        let turn = worker.get("turn").and_then(Value::as_str).unwrap_or("0.0");
        if old_status != new_status {
            let (kind, line) = match new_status.as_str() {
                "completed" => (
                    "finished",
                    format!("worker_id={id} finished its turn (recovered). Call team_check, then team_review."),
                ),
                "failed" => (
                    "failed",
                    format!("worker_id={id} failed (recovered). Call team_status."),
                ),
                "interrupted" => (
                    "interrupted",
                    format!("worker_id={id} was interrupted (recovered). Call team_status, then team_resume it."),
                ),
                _ => ("", String::new()),
            };
            if !kind.is_empty() && !covered(format!("{id}|{kind}|")) {
                let detail = if kind == "interrupted" { "*" } else { turn };
                found.push(Recovered { line, key: format!("{id}|{kind}|{detail}") });
            }
        }
        // Only a worker the lead still acts on gets a recovered checks or proof
        // line: a worker records its own run_checks during its turn (no checks
        // notice exists to recover) and a merged one needs nothing.
        if acts_on_check_results(&new_status) {
            // The newest project check on the worker is the run that just ended.
            let new_checks = worker.get("checks").and_then(Value::as_array);
            let latest_tip = new_checks
                .into_iter()
                .flatten()
                .rev()
                .find(|check| {
                    check
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| !is_proof_check(name))
                })
                .and_then(|check| check.get("tip").and_then(Value::as_str));
            if let Some(tip) = latest_tip {
                let results = results_at(Some(worker), tip);
                if results != results_at(old, tip) && !covered(format!("{id}|checks|{}", short_tip(tip))) {
                    let failed = results.values().filter(|status| *status != "passed").count();
                    let passed = results.len() - failed;
                    let next = if failed == 0 {
                        "Merge it with team_merge."
                    } else {
                        "Route the failures with team_route_fix."
                    };
                    found.push(Recovered {
                        line: format!(
                            "worker_id={id} Mnemo's checks for {id} at {} finished: {passed} passed, {failed} failed (recovered). {next}",
                            short_tip(tip)
                        ),
                        key: format!("{id}|checks|{}", short_tip(tip)),
                    });
                }
            }
            // A proof is a check named PROOF_CHECK that the earlier read lacked.
            let proofs = |worker: Option<&Value>| -> Vec<(String, String)> {
                worker
                    .and_then(|worker| worker.get("checks"))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|check| check.get("name").and_then(Value::as_str) == Some(PROOF_CHECK))
                    .map(|check| {
                        (
                            check.get("status").and_then(Value::as_str).unwrap_or("").to_string(),
                            check.get("tip").and_then(Value::as_str).unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            };
            let old_proofs = proofs(old);
            if let Some((status, tip)) = proofs(Some(worker))
                .into_iter()
                .rev()
                .find(|proof| !old_proofs.contains(proof))
            {
                if !covered(format!("{id}|proof|")) {
                    found.push(Recovered {
                        line: format!(
                            "worker_id={id} regression proof for {id} finished at {}: {status} (recovered).",
                            short_tip(&tip)
                        ),
                        key: format!("{id}|proof|*"),
                    });
                }
            }
        }
    }
    found
}

/// The text `wait` prints for recovered changes: one notice, a line each.
fn recovered_text(changes: &[Recovered]) -> String {
    let mut text = RECOVERED_PREFIX.to_string();
    for change in changes {
        text.push('\n');
        text.push_str(&change.line);
    }
    text
}

/// What `wait` prints for a `/lead/wait` reply. Notices win; otherwise the
/// server's `status` decides, and a reply without one reads as before.
fn describe_wait_reply(reply: &Value, timeout_s: u64) -> String {
    let notices = reply_notices(reply);
    if !notices.is_empty() {
        return notices.join("\n");
    }
    match reply.get("status").and_then(Value::as_str) {
        Some("detached") => DETACHED.to_string(),
        Some("no_project") => NO_PROJECT.to_string(),
        Some("timeout") => format!("no events after {timeout_s} s"),
        _ => "no events".to_string(),
    }
}

/// `wait [--timeout <s>] [--session <id>]`: block until a notice is queued;
/// the text to print.
///
/// When no instance is found, or it stops answering, this keeps looking every
/// `wait_poll` for up to `wait_reach_timeout` (the instance may be restarting)
/// and then says plainly that Mnemo2 is unreachable, instead of exiting at
/// once and having the lead start another waiter, again and again.
///
/// `--session` names the Claude Code session the Stop hook suggested this
/// command for (the session itself cannot know it): staking the lead with
/// that name is what lets the session's own hooks re-attach it after an
/// idle release.
///
/// Every `env.reconcile_every` (five minutes) it also re-reads the workers
/// itself, with no model involved, and returns at once with what changed that
/// no notice announced ([`recover_changes`]). The overall `timeout_s` holds.
pub fn wait(env: &Env, timeout_s: u64, session: Option<&str>) -> String {
    let mut waiter = WaitLoop::new(env, session);
    match waiter.until(Instant::now() + Duration::from_secs(timeout_s), env.wait_reach_timeout) {
        WaitEnd::Reply(reply) => describe_wait_reply(&reply, timeout_s),
        WaitEnd::Recovered(text) => text,
        WaitEnd::Unreachable => NOT_REACHABLE.to_string(),
    }
}

/// How one round of waiting ended.
enum WaitEnd {
    /// A `/lead/wait` reply with notices, a status other than a timeout, or
    /// the timeout at the round's deadline.
    Reply(Value),
    /// The five-minute check found changes no notice announced: the text.
    Recovered(String),
    /// No instance answered for the reach timeout.
    Unreachable,
}

/// The state `wait` keeps across its long-polls: the session it names, the
/// last read of the workers for the five-minute check, and the root of the
/// instance it last reached.
struct WaitLoop<'a> {
    env: &'a Env,
    session: Option<&'a str>,
    baseline: Option<Baseline>,
    root: Option<String>,
}

impl<'a> WaitLoop<'a> {
    fn new(env: &'a Env, session: Option<&'a str>) -> Self {
        Self {
            env,
            session: session.map(str::trim).filter(|session| !session.is_empty()),
            baseline: fetch_reconcile(env, &[]).and_then(|reply| Baseline::parse(&reply)),
            root: None,
        }
    }

    /// Long-poll the instance until a reply ends the wait, the five-minute
    /// check recovers a change, `deadline` passes (the timeout reply), or no
    /// instance answers for `reach_timeout`.
    ///
    /// When no instance is found, or it stops answering, this keeps looking
    /// every `wait_poll` (the instance may be restarting).
    fn until(&mut self, deadline: Instant, reach_timeout: Duration) -> WaitEnd {
        let env = self.env;
        let mut unreachable_since: Option<Instant> = None;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let slice = remaining.min(env.reconcile_every);
            let slice_s = (slice.as_secs() + u64::from(slice.subsec_nanos() > 0)).max(1);
            let slice_started = Instant::now();
            let reply = wait_instance(env).and_then(|instance| {
                self.root = Some(instance.root.clone());
                let mut body = root_body(&instance);
                body["timeout_s"] = json!(slice_s);
                if let Some(session) = self.session {
                    body["session"] = json!(session);
                }
                let read_timeout = Duration::from_secs(slice_s).saturating_add(WAIT_SLACK);
                call(&instance, "/lead/wait", &body, read_timeout)
            });
            if let Some(reply) = reply {
                unreachable_since = None;
                let timed_out = reply_notices(&reply).is_empty()
                    && reply.get("status").and_then(Value::as_str) == Some("timeout");
                if !timed_out || remaining <= slice {
                    return WaitEnd::Reply(reply);
                }
                // A server that answered early still leaves one period between
                // two checks.
                if let Some(rest) = env.reconcile_every.checked_sub(slice_started.elapsed()) {
                    std::thread::sleep(rest);
                }
                if let Some(now) = fetch_reconcile(env, &[]).and_then(|reply| Baseline::parse(&reply)) {
                    if let Some(before) = &self.baseline {
                        let changes = recover_changes(before, &now);
                        if !changes.is_empty() {
                            let keys: Vec<String> =
                                changes.iter().map(|change| change.key.clone()).collect();
                            // Mark them announced, so no waiter shows them twice.
                            let _ = fetch_reconcile(env, &keys);
                            self.baseline = Some(now);
                            return WaitEnd::Recovered(recovered_text(&changes));
                        }
                    }
                    self.baseline = Some(now);
                }
                continue;
            }
            let since = *unreachable_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= reach_timeout {
                return WaitEnd::Unreachable;
            }
            std::thread::sleep(env.wait_poll);
        }
    }
}

// ---- wait --follow ----------------------------------------------------------

/// How long `wait --follow` keeps looking for an instance that is gone or
/// silent before it stops.
pub const FOLLOW_REACH_TIMEOUT: Duration = Duration::from_secs(300);

/// What starts every line `wait --follow` prints.
pub const FOLLOW_PREFIX: &str = "[mnemo]";

/// The one stdout line a notice becomes under `wait --follow`: each line
/// break turns into " ¶ ", so Claude Code's Monitor tool wakes the lead once
/// per notice.
pub fn follow_line(notice: &str) -> String {
    let flat = notice.replace("\r\n", "\n").replace('\r', "\n").replace('\n', " \u{b6} ");
    format!("{FOLLOW_PREFIX} {flat}")
}

/// The last line `wait --follow` prints before it exits.
pub fn follow_stopped_line(reason: &str) -> String {
    format!("{FOLLOW_PREFIX} waiter stopped: {reason}")
}

/// The run-folder file name of a follow waiter's marker.
fn follow_marker_name(pid: u32) -> String {
    format!("waiter-{pid}.json")
}

/// The marker a running `wait --follow` keeps in `<config>/run`: its pid, the
/// project root it waits on and the session it names. The server counts a
/// waiter only while a long-poll is open; the hooks read this marker so a
/// follow waiter between two polls still counts as running. It is removed
/// when the waiter ends; one a killed waiter leaves behind names a dead pid
/// and is ignored (and cleared) by the next reader.
pub struct FollowMarker {
    path: PathBuf,
    pid: u32,
    session: Option<String>,
    root: Option<String>,
}

impl FollowMarker {
    pub fn new(env: &Env, pid: u32, session: Option<&str>) -> Self {
        Self {
            path: env.run_dir.join(follow_marker_name(pid)),
            pid,
            session: session.map(str::to_string),
            root: None,
        }
    }

    /// Record that the waiter waits on `root` (written when it changes).
    pub fn point_at(&mut self, root: &str) {
        if self.root.as_deref() == Some(root) {
            return;
        }
        let body = json!({ "pid": self.pid, "root": root, "session": self.session });
        if std::fs::write(&self.path, body.to_string()).is_ok() {
            self.root = Some(root.to_string());
        }
    }
}

impl Drop for FollowMarker {
    fn drop(&mut self) {
        if self.root.is_some() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// True when a live `wait --follow` waits on `root`. A waiter named for
/// another Claude Code session does not count for `session`.
fn follow_waiter_running(env: &Env, root: &str, session: Option<&str>) -> bool {
    let Ok(entries) = std::fs::read_dir(&env.run_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("waiter-") && name.ends_with(".json")) {
            return false;
        }
        let Some(marker) = std::fs::read_to_string(entry.path())
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        else {
            return false;
        };
        let Some(pid) = marker.get("pid").and_then(Value::as_u64).and_then(|pid| u32::try_from(pid).ok()) else {
            return false;
        };
        if !mnemo_app::instance_marker::pid_alive(pid) {
            let _ = std::fs::remove_file(entry.path());
            return false;
        }
        let same_root = marker
            .get("root")
            .and_then(Value::as_str)
            .is_some_and(|marked| {
                crate::instance::same_path(std::path::Path::new(marked), std::path::Path::new(root))
            });
        let marked_session = marker.get("session").and_then(Value::as_str);
        let same_session = match (marked_session, session) {
            (Some(marked), Some(session)) => marked == session,
            _ => true,
        };
        same_root && same_session
    })
}

/// `wait --follow [--timeout <s>] [--session <id>]`: print every notice as
/// one line through `emit` and keep running. Each round is the plain wait's
/// long-poll (`--timeout` bounds one round), so a notice is drained only when
/// it is about to be printed. Returns why it stopped: no instance answered
/// for `env.follow_reach_timeout`, the server reported the lead released or
/// detached (or the project closed), or `emit` failed (stdout is closed).
/// The caller prints [`follow_stopped_line`] with it.
pub fn follow(
    env: &Env,
    timeout_s: u64,
    session: Option<&str>,
    emit: &mut dyn FnMut(&str) -> bool,
) -> String {
    const STDOUT_CLOSED: &str = "stdout is closed.";
    let mut marker = FollowMarker::new(env, std::process::id(), session);
    let mut waiter = WaitLoop::new(env, session);
    // Mark the waiter before its first long-poll, which may block for long.
    if let Some(instance) = wait_instance(env) {
        marker.point_at(&instance.root);
    }
    loop {
        let deadline = Instant::now() + Duration::from_secs(timeout_s.max(1));
        let end = waiter.until(deadline, env.follow_reach_timeout);
        if let Some(root) = waiter.root.clone() {
            marker.point_at(&root);
        }
        match end {
            WaitEnd::Reply(reply) => {
                let notices = reply_notices(&reply);
                for notice in &notices {
                    if !emit(&follow_line(notice)) {
                        return STDOUT_CLOSED.to_string();
                    }
                }
                if !notices.is_empty() {
                    continue;
                }
                match reply.get("status").and_then(Value::as_str) {
                    Some("timeout") => {}
                    Some("detached") => return DETACHED.to_string(),
                    Some("no_project") => return NO_PROJECT.to_string(),
                    // An empty reply of an unknown kind: pause before the
                    // next round, so a server that answers at once is not
                    // asked in a tight loop.
                    _ => std::thread::sleep(env.wait_poll),
                }
            }
            WaitEnd::Recovered(text) => {
                if !emit(&follow_line(&text)) {
                    return STDOUT_CLOSED.to_string();
                }
            }
            WaitEnd::Unreachable => {
                return format!(
                    "no Mnemo2 instance answered for {} s. {NOT_REACHABLE}",
                    env.follow_reach_timeout.as_secs()
                )
            }
        }
    }
}
#[cfg(test)]
#[path = "hooks_tests.rs"]
mod tests;
