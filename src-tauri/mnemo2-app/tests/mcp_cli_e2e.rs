// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Process-level tests of the `mnemo2-mcp` command line: the real binary is
//! run with a sandboxed config dir (`MNEMO_HOME`), a project folder and, where
//! a test needs a running Mnemo2, a loopback fake instance that this test
//! process hosts and a run file that names it.
//!
//! Every directory comes from `tempfile::tempdir()`, which lives under the
//! checkout's `target/` (`.cargo/config.toml` `[env]`), never the system temp
//! folder. Every listener is bound to 127.0.0.1 on an OS-picked port.
//!
//! Gated behind mnemo2-app's `slow-e2e` feature (`[[test]] required-features`):
//! one wait test alone takes its full 60 s guard, so `cargo test --workspace`
//! skips this suite and the `slow-e2e` check command in `.coding/checks.toml`
//! runs it only for a change that can reach the `mnemo2-mcp` CLI or the MCP
//! protocol. The lead, the merge train and CI run it always.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

/// How long one helper run may take before the test calls it hung. Long on
/// purpose: only a real hang trips it, never a loaded machine.
const HANG_GUARD: Duration = Duration::from_secs(240);

/// What the binary did.
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

/// One request the fake instance saw.
#[derive(Clone, Debug)]
struct Seen {
    path: String,
    body: Value,
}

/// A fake Mnemo2: answers `/health` and one canned JSON reply per path, and
/// records every request. Dropping it leaves its thread parked on `accept`
/// until the test process exits; nothing else can reach the loopback port.
struct FakeInstance {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
    /// Set by [`FakeInstance::stop`]: every connection is dropped unanswered.
    stopped: Arc<AtomicBool>,
}

/// Replies a path hands out one per request, in order. Once they run out, a
/// request to that path is held open until the instance stops.
type Script = Arc<Mutex<HashMap<String, VecDeque<Value>>>>;

impl FakeInstance {
    fn start(replies: &[(&str, Value)], health: Value) -> FakeInstance {
        FakeInstance::start_scripted(replies, &[], health)
    }

    fn start_scripted(
        replies: &[(&str, Value)],
        scripted: &[(&str, Vec<Value>)],
        health: Value,
    ) -> FakeInstance {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind fake instance");
        let port = listener.local_addr().expect("addr").port();
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let mut table: HashMap<String, Value> = replies
            .iter()
            .map(|(path, reply)| (path.to_string(), reply.clone()))
            .collect();
        table.insert("/health".into(), health);
        let script: Script = Arc::new(Mutex::new(
            scripted
                .iter()
                .map(|(path, replies)| (path.to_string(), replies.iter().cloned().collect()))
                .collect(),
        ));
        let stopped = Arc::new(AtomicBool::new(false));
        let log = Arc::clone(&seen);
        let halt = Arc::clone(&stopped);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let table = table.clone();
                let log = Arc::clone(&log);
                let script = Arc::clone(&script);
                let halt = Arc::clone(&halt);
                std::thread::spawn(move || serve(stream, &table, &script, &halt, &log));
            }
        });
        FakeInstance { port, seen, stopped }
    }

    /// Stop answering: held requests and every later one are dropped.
    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    fn requests_to(&self, path: &str) -> Vec<Value> {
        self.seen
            .lock()
            .expect("seen")
            .iter()
            .filter(|seen| seen.path == path)
            .map(|seen| seen.body.clone())
            .collect()
    }
}

fn serve(
    mut stream: TcpStream,
    table: &HashMap<String, Value>,
    script: &Script,
    stopped: &AtomicBool,
    log: &Mutex<Vec<Seen>>,
) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let (head, body) = loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let length: usize = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse().ok())
                .unwrap_or(0);
            if buf.len() >= end + 4 + length {
                break (head, buf[end + 4..end + 4 + length].to_vec());
            }
        }
        match stream.read(&mut chunk) {
            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => return,
        }
    };
    let path = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("")
        .to_string();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if stopped.load(Ordering::SeqCst) {
        return;
    }
    log.lock().expect("seen").push(Seen {
        path: path.clone(),
        body,
    });
    let scripted = {
        let mut script = script.lock().expect("script");
        script.get_mut(&path).map(VecDeque::pop_front)
    };
    let (status, text) = match (scripted, table.get(&path)) {
        (Some(Some(reply)), _) => ("200 OK", reply.to_string()),
        // The script ran out: hold the request, as a long-poll with nothing
        // to say does, until the instance stops.
        (Some(None), _) => {
            while !stopped.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(20));
            }
            return;
        }
        (None, Some(reply)) => ("200 OK", reply.to_string()),
        (None, None) => ("404 Not Found", "{}".to_string()),
    };
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{text}",
        text.len()
    );
    let _ = stream.write_all(reply.as_bytes());
    let _ = stream.flush();
}

/// A sandboxed config dir and an empty project folder.
struct Sandbox {
    _dir: tempfile::TempDir,
    config: PathBuf,
    project: PathBuf,
}

impl Sandbox {
    fn new() -> Sandbox {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dunce::canonicalize(dir.path()).expect("canonical tempdir");
        let config = base.join("config");
        let project = base.join("proj");
        std::fs::create_dir_all(config.join("run")).expect("run dir");
        std::fs::create_dir_all(&project).expect("project dir");
        Sandbox {
            _dir: dir,
            config,
            project,
        }
    }

    /// Write the run file a running Mnemo2 would, naming `fake`'s port and
    /// this folder as its open project.
    fn run_file(&self, fake: &FakeInstance) {
        let pid = std::process::id();
        let body = json!({
            "pid": pid,
            "port": fake.port,
            "token": "tok",
            "version": "test",
            "project": self.project.to_string_lossy(),
            "started_ms": 1000,
        });
        std::fs::write(
            self.config.join("run").join(format!("mnemo2-{pid}.json")),
            body.to_string(),
        )
        .expect("write run file");
    }

    fn health(&self) -> Value {
        json!({ "pid": std::process::id(), "version": "test", "project": self.project.to_string_lossy() })
    }

    /// Register the project folder, as Mnemo2's project list does.
    fn register(&self) {
        std::fs::write(
            self.config.join("projects.toml"),
            format!("[[project]]\nname = \"p0\"\npath = '{}'\n", self.project.display()),
        )
        .expect("write projects.toml");
    }

    /// Run `mnemo2-mcp <args>` with `stdin_text` on stdin, in the project folder.
    fn run(&self, args: &[&str], stdin_text: &str) -> Run {
        let mut child = Command::new(env!("CARGO_BIN_EXE_mnemo2-mcp"))
            .args(args)
            .current_dir(&self.project)
            .env("MNEMO_HOME", &self.config)
            .env("MNEMO2_MCP_NO_DELEGATE", "1")
            .env_remove("CLAUDE_PROJECT_DIR")
            .env_remove("MNEMO2_EXE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn mnemo2-mcp");
        let mut stdin = child.stdin.take().expect("stdin");
        let input = stdin_text.to_string();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
            drop(stdin);
            let _ = tx.send(child.wait_with_output());
        });
        let output = rx
            .recv_timeout(HANG_GUARD)
            .expect("mnemo2-mcp hung")
            .expect("mnemo2-mcp output");
        Run {
            code: output.status.code().expect("exit code"),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn event(&self, payload: Value) -> Run {
        self.run(&[], &payload.to_string())
    }

    fn cwd(&self) -> String {
        self.project.to_string_lossy().into_owned()
    }
}

fn parse(run: &Run) -> Value {
    serde_json::from_str(run.stdout.trim()).unwrap_or_else(|err| {
        panic!("stdout is not one JSON document ({err}): {:?}", run.stdout)
    })
}

#[test]
fn mcp_unknown_subcommand_prints_usage_and_exits_2() {
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["frobnicate"], "");
    assert_eq!(run.code, 2, "{}", run.stderr);
    assert!(run.stdout.is_empty(), "usage goes to stderr: {:?}", run.stdout);
    assert!(run.stderr.contains("usage: mnemo2-mcp serve"), "{}", run.stderr);
    // A `wait` whose arguments do not parse is the same usage error.
    let run = sandbox.run(&["wait", "--timeout", "soon"], "");
    assert_eq!(run.code, 2, "{}", run.stderr);
    assert!(run.stderr.contains("usage: mnemo2-mcp"), "{}", run.stderr);
}

#[test]
fn mcp_hook_session_start_prints_the_summary_and_the_waiter_command() {
    let sandbox = Sandbox::new();
    let fake = FakeInstance::start(
        &[(
            "/lead/notices",
            json!({"attached": true, "summary": "PROJECT SUMMARY", "notices": []}),
        )],
        sandbox.health(),
    );
    sandbox.run_file(&fake);
    let run = sandbox.event(json!({
        "hook_event_name": "SessionStart", "cwd": sandbox.cwd(), "session_id": "sess-1"
    }));
    assert_eq!(run.code, 0, "{}", run.stderr);
    let out = parse(&run);
    assert_eq!(out["hookSpecificOutput"]["hookEventName"], "SessionStart");
    let context = out["hookSpecificOutput"]["additionalContext"].as_str().expect("context");
    assert!(context.contains("PROJECT SUMMARY"), "{context}");
    assert!(context.contains("wait --session sess-1"), "{context}");
    let asked = fake.requests_to("/lead/notices");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["session_start"], true);
    assert_eq!(asked[0]["session"], "sess-1");
}

#[test]
fn mcp_hook_post_tool_use_drains_notices_into_context() {
    let sandbox = Sandbox::new();
    let fake = FakeInstance::start(
        &[("/lead/notices", json!({"attached": true, "notices": ["worker w1 finished"]}))],
        sandbox.health(),
    );
    sandbox.run_file(&fake);
    let run = sandbox.event(json!({
        "hook_event_name": "PostToolUse", "tool_name": "Bash", "cwd": sandbox.cwd()
    }));
    assert_eq!(run.code, 0, "{}", run.stderr);
    let out = parse(&run);
    assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    let context = out["hookSpecificOutput"]["additionalContext"].as_str().expect("context");
    assert!(context.contains("- worker w1 finished"), "{context}");
    assert_eq!(fake.requests_to("/lead/notices")[0]["mode"], "drain");
}

#[test]
fn mcp_hook_stop_blocks_while_workers_run_without_a_waiter() {
    let sandbox = Sandbox::new();
    let fake = FakeInstance::start(
        &[(
            "/lead/notices",
            json!({"attached": true, "active_workers": 2, "waiter_alive": false, "notices": []}),
        )],
        sandbox.health(),
    );
    sandbox.run_file(&fake);
    let run = sandbox.event(json!({
        "hook_event_name": "Stop", "cwd": sandbox.cwd(), "session_id": "sess-2"
    }));
    assert_eq!(run.code, 0, "{}", run.stderr);
    let out = parse(&run);
    assert_eq!(out["decision"], "block");
    let reason = out["reason"].as_str().expect("reason");
    assert!(reason.contains("2 Mnemo worker(s)"), "{reason}");
    assert!(reason.contains("wait --session sess-2"), "{reason}");
    assert_eq!(fake.requests_to("/lead/notices")[0]["mode"], "peek", "a Stop check only peeks");
}

#[test]
fn mcp_hook_pre_tool_use_agent_prints_the_gate_decision() {
    let sandbox = Sandbox::new();
    let fake = FakeInstance::start(
        &[(
            "/lead/gate-agent",
            json!({"decision": "deny", "reason": "use a Mnemo worker"}),
        )],
        sandbox.health(),
    );
    sandbox.run_file(&fake);
    let run = sandbox.event(json!({
        "hook_event_name": "PreToolUse", "tool_name": "Agent", "cwd": sandbox.cwd(),
        "tool_input": {"prompt": "do it"}
    }));
    assert_eq!(run.code, 0, "{}", run.stderr);
    let out = parse(&run);
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_eq!(out["hookSpecificOutput"]["permissionDecisionReason"], "use a Mnemo worker");
    let asked = fake.requests_to("/lead/gate-agent");
    assert_eq!(asked[0]["subagent_type"], "general-purpose");
    assert_eq!(asked[0]["prompt"], "do it");
}

#[test]
fn mcp_hook_pre_tool_use_grep_hints_memory_search_for_a_registered_project() {
    let sandbox = Sandbox::new();
    sandbox.register();
    let event = json!({
        "hook_event_name": "PreToolUse", "tool_name": "Grep", "cwd": sandbox.cwd(),
        "tool_input": {"pattern": "DECISION: retry budget"}
    });
    let run = sandbox.event(event.clone());
    assert_eq!(run.code, 0, "{}", run.stderr);
    let out = parse(&run);
    assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    let context = out["hookSpecificOutput"]["additionalContext"].as_str().expect("context");
    assert!(context.contains("memory_search"), "{context}");

    // The same search in an unregistered project earns no hint.
    let other = Sandbox::new();
    let run = other.event(event);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stdout.is_empty(), "{:?}", run.stdout);
}

#[test]
fn mcp_hook_worktree_create_prints_the_claimed_folder_and_rejects_bad_names() {
    let sandbox = Sandbox::new();
    let claimed = sandbox.project.join("claimed-worktree");
    // A folder git resolves: the hook answers only once Claude Code's own
    // git check will pass there (bug 471525a2).
    std::fs::create_dir_all(&claimed).expect("claimed folder");
    let init = std::process::Command::new("git")
        .arg("-C")
        .arg(&claimed)
        .args(["init", "-q"])
        .status()
        .expect("git runs");
    assert!(init.success(), "git init");
    let fake = FakeInstance::start(
        &[(
            "/lead/worktree-claim",
            json!({"worktree": claimed.to_string_lossy()}),
        )],
        sandbox.health(),
    );
    sandbox.run_file(&fake);
    let run = sandbox.event(json!({
        "hook_event_name": "WorktreeCreate", "cwd": sandbox.cwd(), "name": "agent-7"
    }));
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(Path::new(run.stdout.trim()), claimed);
    assert_eq!(fake.requests_to("/lead/worktree-claim")[0]["name"], "agent-7");

    // Unlike the other hooks, a worktree hook that cannot answer fails loudly.
    let run = sandbox.event(json!({
        "hook_event_name": "WorktreeCreate", "cwd": sandbox.cwd(), "name": "../escape"
    }));
    assert_eq!(run.code, 1);
    assert!(run.stdout.is_empty(), "{:?}", run.stdout);
    assert!(run.stderr.contains("unusable worktree name"), "{}", run.stderr);
}

#[test]
fn mcp_hook_worktree_remove_without_a_path_is_a_quiet_success() {
    let sandbox = Sandbox::new();
    let run = sandbox.event(json!({
        "hook_event_name": "WorktreeRemove", "cwd": sandbox.cwd()
    }));
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stdout.is_empty(), "{:?}", run.stdout);
}

#[test]
fn mcp_hook_ignores_unknown_events_and_bad_arguments_with_exit_0() {
    let sandbox = Sandbox::new();
    let run = sandbox.event(json!({"hook_event_name": "SubagentStop", "cwd": sandbox.cwd()}));
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stdout.is_empty(), "{:?}", run.stdout);
    assert!(run.stderr.contains("not a known hook event"), "{}", run.stderr);

    let run = sandbox.run(&["notices", "--bogus"], "{}");
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stdout.is_empty(), "{:?}", run.stdout);
    assert!(run.stderr.contains("ignoring this hook call"), "{}", run.stderr);
}

#[test]
fn mcp_hook_with_explicit_arguments_runs_the_same_hook() {
    let sandbox = Sandbox::new();
    let fake = FakeInstance::start(
        &[("/lead/notices", json!({"attached": true, "notices": ["from args"]}))],
        sandbox.health(),
    );
    sandbox.run_file(&fake);
    let payload = json!({"cwd": sandbox.cwd()}).to_string();
    let run = sandbox.run(&["notices", "--drain"], &payload);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let context = parse(&run)["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("context")
        .to_string();
    assert!(context.contains("- from args"), "{context}");
}

#[test]
fn mcp_plugin_dir_prints_one_absolute_path() {
    let sandbox = Sandbox::new();
    let plugin = sandbox.config.join("claude-plugin").join("plugin");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).expect("manifest dir");
    std::fs::write(plugin.join(".claude-plugin").join("plugin.json"), "{}")
        .expect("write manifest");
    let helper = if cfg!(windows) { "mnemo2-mcp.exe" } else { "mnemo2-mcp" };
    std::fs::create_dir_all(plugin.join("bin")).expect("bin dir");
    std::fs::write(plugin.join("bin").join(helper), "helper").expect("write helper");

    let run = sandbox.run(&["plugin-dir"], "");
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stderr.is_empty(), "{}", run.stderr);
    let lines: Vec<&str> = run.stdout.lines().collect();
    assert_eq!(lines.len(), 1, "{:?}", run.stdout);
    let printed = Path::new(lines[0]);
    assert!(printed.is_absolute(), "{:?}", lines[0]);
    assert!(!lines[0].starts_with(r"\\?\"), "{:?}", lines[0]);
    assert_eq!(printed, dunce::canonicalize(&plugin).expect("canonical plugin dir"));
}

#[test]
fn mcp_plugin_dir_fails_before_mnemo2_ran() {
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["plugin-dir"], "");
    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(run.stdout.is_empty(), "{:?}", run.stdout);
    assert!(run.stderr.contains("is missing"), "{}", run.stderr);
    assert!(run.stderr.contains("Start Mnemo2 once"), "{}", run.stderr);

    // Extra arguments are a usage error, like every other bad call.
    let run = sandbox.run(&["plugin-dir", "extra"], "");
    assert_eq!(run.code, 2, "{}", run.stderr);
    assert!(run.stdout.is_empty(), "{:?}", run.stdout);
    assert!(run.stderr.contains("plugin-dir"), "{}", run.stderr);
}

#[test]
fn mcp_wait_prints_the_notices_a_live_instance_reports() {
    let sandbox = Sandbox::new();
    let fake = FakeInstance::start(
        &[("/lead/wait", json!({"notices": ["w1 done", "w2 failed"]}))],
        sandbox.health(),
    );
    sandbox.run_file(&fake);
    let run = sandbox.run(&["wait", "--timeout", "5", "--session", "sess-3"], "");
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.stdout.trim(), "w1 done\nw2 failed");
    let asked = fake.requests_to("/lead/wait");
    assert_eq!(asked[0]["timeout_s"], 5);
    assert_eq!(asked[0]["session"], "sess-3");

    let quiet = FakeInstance::start(&[("/lead/wait", json!({"status": "timeout"}))], sandbox.health());
    sandbox.run_file(&quiet);
    let run = sandbox.run(&["wait", "--timeout", "7"], "");
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.stdout.trim(), "no events after 7 s");
}

/// `wait --follow` prints one line per notice and keeps running; a stopped
/// instance ends it with the stopped line (its five-minute patience is cut to
/// one second through the helper's test-only override).
#[test]
fn wait_follow_prints_each_notice_as_one_line_and_keeps_running() {
    let sandbox = Sandbox::new();
    let fake = FakeInstance::start_scripted(
        &[],
        &[(
            "/lead/wait",
            vec![
                json!({"notices": ["w1 finished\nits turn"], "status": "notices"}),
                json!({"notices": ["w2 failed"], "status": "notices"}),
            ],
        )],
        sandbox.health(),
    );
    sandbox.run_file(&fake);
    let mut child = Command::new(env!("CARGO_BIN_EXE_mnemo2-mcp"))
        .args(["wait", "--follow", "--session", "sess-5"])
        .current_dir(&sandbox.project)
        .env("MNEMO_HOME", &sandbox.config)
        .env("MNEMO2_MCP_NO_DELEGATE", "1")
        .env("MNEMO2_MCP_FOLLOW_REACH_S", "1")
        .env_remove("CLAUDE_PROJECT_DIR")
        .env_remove("MNEMO2_EXE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mnemo2-mcp");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let next = || rx.recv_timeout(HANG_GUARD).expect("a line from wait --follow");
    assert_eq!(next(), "[mnemo] w1 finished \u{b6} its turn");
    assert_eq!(next(), "[mnemo] w2 failed");
    // The third long-poll is open: the waiter is still running.
    let started = std::time::Instant::now();
    while fake.requests_to("/lead/wait").len() < 3 {
        assert!(started.elapsed() < HANG_GUARD, "no third long-poll");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(child.try_wait().expect("try_wait").is_none(), "wait --follow exited early");
    for asked in fake.requests_to("/lead/wait") {
        assert_eq!(asked["session"], "sess-5");
    }

    // Mnemo2 stops: its run file goes and it answers nothing more.
    fake.stop();
    std::fs::remove_file(
        sandbox
            .config
            .join("run")
            .join(format!("mnemo2-{}.json", std::process::id())),
    )
    .expect("remove run file");
    let last = next();
    assert!(last.starts_with("[mnemo] waiter stopped: "), "{last}");
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done_tx.send(child.wait());
    });
    let status = done_rx
        .recv_timeout(HANG_GUARD)
        .expect("wait --follow hung")
        .expect("exit status");
    assert_eq!(status.code(), Some(0));
    // No marker is left behind.
    let leftovers: Vec<_> = std::fs::read_dir(sandbox.config.join("run"))
        .expect("run dir")
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("waiter-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// The wait loop retries for the helper's real 60 s reach timeout, so this one
/// takes about a minute; there is no knob to shorten it from outside.
#[test]
fn mcp_wait_without_an_instance_exits_with_a_reachable_message() {
    let sandbox = Sandbox::new();
    let run = sandbox.run(&["wait", "--timeout", "1"], "");
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(
        run.stdout.contains("Mnemo2 is not reachable for this project"),
        "{:?}",
        run.stdout
    );
    assert!(run.stdout.contains("Do not restart the waiter"), "{:?}", run.stdout);
}
