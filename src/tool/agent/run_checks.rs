// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! `run_checks` — run the project's check commands in ONE call (plan 5b85ab61
//! step 3).
//!
//! A worker used to type each `.coding/checks.toml` command into `shell`, read a
//! raw wall of output, and hope the host counted the run. `run_checks` runs
//! EVERY allow-listed check command of the session, in order, from the checkout
//! root, and answers with one block per command — `PASS`/`FAIL`, the exit code
//! and the run time — followed by the failing lines pulled out of the output,
//! ranked: the failing tests, their panics and jest/vitest failures first, then
//! a compiler `error`/`warning` header with its ` --> file:line:col` and
//! svelte-check errors, with git's line-ending chatter never matched at all —
//! then a `N passed, M failed` summary.
//!
//! # Recorded checks
//!
//! The tree probe is the same one `shell` runs for a counted check: the content
//! tree BEFORE and AFTER each command rides the result's `data`. The team pump
//! turns an entry that exited 0, ran the exact allow-listed command from the
//! checkout and measured an unchanged tree into a recorded check against the
//! tip (`pump::counted_checks`) — exactly what the equivalent counted `shell`
//! run records, no more.
//!
//! A passing command that changed the tree cannot certify the commit: its block
//! says `- changed files; not recorded` and the pump ignores it.
//!
//! # Safety
//!
//! `NeedsApproval`, like `shell`: it executes project commands. The commands are
//! never model text — they are the session's validated allow-list, the exact
//! strings `shell` counts, and the tool takes no command argument of its own.
//! One guard follows from that: an entry matching a configured core git
//! operation (`git push`, ...) is REFUSED instead of run, so the tool can never
//! become a way around the `never_auto_for` gate `shell` and `git` enforce. The
//! remaining checks still run.
//!
//! # Lanes
//!
//! [`RunChecksTool::with_lanes`] names a lane per command (Mnemo's `[lanes]`
//! table of `.coding/checks.toml`). Without it, or with a single lane, the
//! commands run one after another, each in its own machine heavy slot, exactly
//! as before. With two or more lanes, the lanes run at the same time under ONE
//! heavy slot held for the whole lane phase; within a lane the commands run in
//! the configured order. Every lane but [`MAIN_LANE`] builds in its own
//! `CARGO_TARGET_DIR` (`<checkout>/target/lane-<name>`), so cargo's target lock
//! never makes one lane wait for another. The tree probe then brackets the
//! whole lane phase, and a head move in any lane stops every lane.
//!
//! # Healing a broken Rust build cache
//!
//! A cargo command that fails with both halves of a broken incremental cache
//! (rustc's "did not finalize incremental compilation session directory" and a
//! link failure) is healed by [`super::cache_heal`] and run exactly once more,
//! inside its own lane: the same `CARGO_TARGET_DIR`, the same live output, and a
//! heavy slot again only when the command holds its own. The retry's result is
//! the command's result, and its headline says what was healed
//! (`exit 0, 512.3s; healed a broken incremental cache (cleaned 3 crates) and
//! retried`), so the notice, the recorded check detail and the Checks view show
//! it without a field of their own; the entry also carries it as `healed`.
//! [`RunChecksTool::with_cache_heal`] or `[heal] incremental_cache = false` in
//! the checkout's `.coding/checks.toml` switches it off.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use super::cache_heal::{
    load_heal_setting, run_with_heal, HealHost, HealTarget, HealedAttempt, SystemHealHost,
};
use super::cap_tool_output;
use super::sandbox::Sandbox;
use super::shell::{
    combine_streams, command_is_core_git_op, run_command, run_command_with_env,
    validated_check_command, RunLimits, RunOutcome, DEFAULT_SILENCE, DEFAULT_TOTAL,
};
use crate::config::MachineConfig;
use crate::host::machine_slots::{wait_note, HeavySlots, SlotGuard};
use crate::project::git_ops::{content_tree, HeadState};
use crate::project::git_seam::{cli_git, Git};
use crate::provider::ToolSchema;
use crate::tool::agent::read_files::invalid_args_error;
use crate::tool::agent::tool_contract;
use crate::tool::{OutputSink, SafetyLevel, Tool, ToolCategory, ToolResult};

/// What an empty check list reports: the fix is the project's own config file,
/// not a different tool.
const NO_CHECKS_MESSAGE: &str = "no checks configured: add commands to .coding/checks.toml";

/// How many diagnostic lines a FAIL block shows before it says how many it
/// dropped.
const MAX_DIAGNOSTIC_LINES: usize = 15;

/// How many raw output lines a FAIL block shows when nothing matched a
/// diagnostic pattern — the plain tail is all the evidence there is then.
const FALLBACK_TAIL_LINES: usize = 20;

/// One step of a `run_checks` call, as an observer ([`RunChecksTool::with_progress`])
/// hears it while the call runs: Mnemo's Checks view shows the running command
/// and a live tail of its output from these.
#[derive(Debug, Clone, Copy)]
pub enum CheckProgress<'a> {
    /// The command at `index` (in the configured order) starts.
    CommandStarted { index: usize, command: &'a str },
    /// A chunk of output, from either stream, of the command at `index`, or
    /// (`index` `None`) of the npm install a fresh checkout gets before its
    /// first command and of a lane phase's wait for a build slot.
    Output { index: Option<usize>, text: &'a str },
    /// The command at `index` ended: whether it exited 0, and how long it ran.
    CommandFinished {
        index: usize,
        command: &'a str,
        passed: bool,
        elapsed: Duration,
    },
}

/// The observer a [`RunChecksTool`] calls at every [`CheckProgress`] step.
pub type CheckProgressFn = Arc<dyn Fn(CheckProgress<'_>) + Send + Sync>;

/// The lane of a command without one: the checkout's normal target folder.
pub const MAIN_LANE: &str = "main";

/// The environment variable that gives a non-main lane its own target folder.
const CARGO_TARGET_DIR: &str = "CARGO_TARGET_DIR";

/// How one command of a run is run.
struct CommandMode<'a> {
    /// Probe the content tree around this command alone (a sequential run); a
    /// lane run probes once around all lanes instead.
    probe: bool,
    /// Wait for a machine heavy slot for this command alone (a sequential run);
    /// a lane run holds one slot for the whole lane phase instead.
    slotted: bool,
    /// The lane's environment additions (its `CARGO_TARGET_DIR`).
    env: &'a [(&'static str, PathBuf)],
    /// Whether a cargo command that failed with a broken incremental cache is
    /// healed and run once more (plan ebcbdbef): `[heal] incremental_cache`
    /// of the checkout, unless [`RunChecksTool::with_cache_heal`] decided.
    heal: bool,
}

/// What running one command left, before its block and entry are written.
enum CommandRun {
    /// A core git operation: refused, never run.
    Refused,
    /// The command ran (or could not start).
    Ran {
        outcome: RunOutcome,
        elapsed: Duration,
        /// How long it waited for its own heavy slot.
        waited: Duration,
        /// The content tree before and after this command alone; `None` in a
        /// lane run, whose probe brackets the whole lane phase.
        trees: Option<(String, String)>,
        /// What the heal did, when it ran: the sentence that joins the
        /// command's headline.
        heal_note: Option<String>,
    },
}

/// One command's finished block and entry, and whether it passed.
struct CommandReport {
    block: String,
    entry: Value,
    passed: bool,
}

/// Arguments for `run_checks`.
#[derive(Debug, Deserialize)]
struct RunChecksArgs {
    /// A short human-readable label of what this call does (e.g. "running the
    /// project checks"). The model fills this in so the UI can show it in the
    /// tool card header.
    ///
    /// Consumed by the frontend from the raw tool-call args (Mnemo2's
    /// `argLabel` helper), so it is never read in Rust — it is kept here so
    /// serde parses and validates it, like `shell`'s and `job`'s.
    #[expect(dead_code, reason = "consumed by the frontend from raw tool-call args")]
    purpose: String,
}

/// `run_checks` — run every allow-listed check command in one call.
pub struct RunChecksTool {
    sandbox: Sandbox,
    /// The session's check commands, validated for exact allow-list membership
    /// (the same filter and the same strings `ShellTool::with_check_commands`
    /// uses, so a run here can never be wider than a counted `shell` run).
    check_commands: Vec<String>,
    /// The shared core-operation list `ShellTool` holds: a check command that
    /// IS a core git operation is refused rather than run.
    core_operations: Arc<RwLock<Vec<String>>>,
    /// The silence limit and the hard cap applied to every check run (plan
    /// 5b85ab61): the shell defaults unless a test overrides them.
    limits: RunLimits,
    /// Machine-wide heavy-command limit (the `[general.machine]` section, plan
    /// d3336a8a). Every check run is heavy, so every check waits for one of the
    /// machine's slots.
    machine: Arc<RwLock<MachineConfig>>,
    /// The machine's heavy-slot directory (`<config dir>/run/heavy`). `None`
    /// (headless, unit tests) runs checks unslotted.
    slots_dir: Option<PathBuf>,
    /// Who hears each command start, its output and its end; `None` for a run
    /// nobody watches. Never changes the result.
    progress: Option<CheckProgressFn>,
    /// Whether a command that changes the checkout's HEAD fails the whole run
    /// (Mnemo's own check runs, plan 0855d667): see [`Self::with_head_guard`].
    head_guard: bool,
    /// Whether a failing command's entry carries its full output's tail: see
    /// [`Self::with_full_output`].
    full_output: bool,
    /// The lane of each entry of `check_commands`, in the same order: see
    /// [`Self::with_lanes`]. Empty (or of another length) runs every command
    /// in [`MAIN_LANE`].
    lanes: Vec<String>,
    /// The git the head guard reads and restores HEAD through: [`cli_git`]
    /// unless [`Self::with_git`] hands it another (Mnemo's own seam, or the
    /// fake in tests).
    git: Arc<dyn Git>,
    /// Whether the broken-incremental-cache heal is on; `None` reads
    /// `[heal] incremental_cache` of the checkout's `.coding/checks.toml` when
    /// the call runs: see [`Self::with_cache_heal`].
    heal: Option<bool>,
    /// The machine the heal talks to: [`SystemHealHost`] unless
    /// [`Self::with_heal_host`] hands it another (the fake in tests).
    heal_host: Arc<dyn HealHost>,
}

/// What the live view hears before a healed command's second run.
const HEAL_RETRY_PROGRESS: &str = "Mnemo found a broken incremental build cache: cleaning this workspace's crates and running the command once more.\n";

/// The most of a failing command's output a [`RunChecksTool::with_full_output`]
/// entry keeps: its last 256 KiB, counted after libtest's passing and ignored
/// test lines are dropped ([`without_passing_test_lines`]).
pub const FULL_OUTPUT_TAIL_BYTES: usize = 256 * 1024;

/// `text` without libtest's per-test lines for passing and ignored tests.
///
/// A line is dropped when its trimmed form starts with `test ` and ends with
/// ` ... ok` or ` ... ignored`, or contains ` ... ignored, ` (an ignored test's
/// reason). Everything else stays, in order, with its line ending: the
/// `... FAILED` lines, the `running N tests` banners, the `Running …` binary
/// headings, the `---- <name> stdout ----` sections and their panics, both
/// `failures:` lists, every `test result:` line and cargo's own blocks.
///
/// The flake rerun reads failing names and counts from a capped full output,
/// and a passing line carries neither: this repository's 5,981 tests print
/// about 483 KiB of them, which alone outgrew [`FULL_OUTPUT_TAIL_BYTES`] and
/// pushed the failure out of the tail (plan b142f825).
fn without_passing_test_lines(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        let passing = trimmed.starts_with("test ")
            && (trimmed.ends_with(" ... ok")
                || trimmed.ends_with(" ... ignored")
                || trimmed.contains(" ... ignored, "));
        if !passing {
            kept.push_str(line);
        }
    }
    kept
}

/// The last [`FULL_OUTPUT_TAIL_BYTES`] of `text` (cut on a character
/// boundary), and whether anything before them was cut.
///
/// `text` is the command's output without its passing and ignored test lines
/// ([`without_passing_test_lines`]): they outgrew the cap as the suite grew.
fn output_tail(text: &str) -> (&str, bool) {
    if text.len() <= FULL_OUTPUT_TAIL_BYTES {
        return (text, false);
    }
    let mut start = text.len() - FULL_OUTPUT_TAIL_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    (&text[start..], true)
}

/// The error a guarded run returns when HEAD only moved forward on its branch
/// (a commit landed on it while the run went on): nothing is restored.
fn moved_forward_error(branch: &str, before: &str, after: &str) -> String {
    let short = |commit: &str| commit.get(..8).unwrap_or(commit).to_string();
    format!(
        "the branch {branch} moved forward from {} to {} during the run (a commit landed); \
         the run was discarded and the branch left as it is",
        short(before),
        short(after)
    )
}

/// The error a guarded run returns when a command moved the checkout's HEAD.
fn head_moved_error(before: &HeadState, after: &str, command: &str, restore: &str) -> String {
    format!(
        "a check command changed the checkout's HEAD from {before} to {after} (a test is \
         touching the enclosing repository); the last command was `{command}`; {restore}; \
         nothing from this run is recorded as passed"
    )
}

impl RunChecksTool {
    /// A tool confined to `sandbox`, using the shell's [`DEFAULT_SILENCE`] and
    /// [`DEFAULT_TOTAL`] limits.
    pub fn new(sandbox: Sandbox) -> Self {
        Self {
            sandbox,
            check_commands: Vec::new(),
            core_operations: Arc::new(RwLock::new(vec!["merge".to_string(), "push".to_string()])),
            limits: RunLimits {
                silence: Some(DEFAULT_SILENCE),
                total: DEFAULT_TOTAL,
            },
            machine: Arc::new(RwLock::new(MachineConfig::default())),
            slots_dir: None,
            progress: None,
            head_guard: false,
            full_output: false,
            lanes: Vec::new(),
            git: cli_git(),
            heal: None,
            heal_host: Arc::new(SystemHealHost),
        }
    }

    /// Switch the broken-incremental-cache heal on or off for this tool.
    /// Without it the setting is read from the checkout the commands run in
    /// (`[heal] incremental_cache` in `.coding/checks.toml`, default on), so a
    /// worker session's own `run_checks` and Mnemo's runs agree.
    pub fn with_cache_heal(mut self, enabled: bool) -> Self {
        self.heal = Some(enabled);
        self
    }

    /// Heal through `host` instead of the real machine (tests).
    pub fn with_heal_host(mut self, host: Arc<dyn HealHost>) -> Self {
        self.heal_host = host;
        self
    }

    /// Run the head guard ([`Self::with_head_guard`]) through `git`.
    pub fn with_git(mut self, git: Arc<dyn Git>) -> Self {
        self.git = git;
        self
    }

    /// Run the commands in lanes: one lane name per entry of the check
    /// commands, in their order (so call it after
    /// [`Self::with_check_commands`]). Commands in different lanes run at the
    /// same time; every lane but [`MAIN_LANE`] builds in
    /// `<checkout>/target/lane-<name>`. A list of another length is ignored
    /// and every command runs in [`MAIN_LANE`], one after another.
    pub fn with_lanes(mut self, lanes: Vec<String>) -> Self {
        self.lanes = lanes;
        self
    }

    /// The lane of the command at `index`.
    fn lane_of(&self, index: usize) -> &str {
        if self.lanes.len() == self.check_commands.len() {
            self.lanes[index].as_str()
        } else {
            MAIN_LANE
        }
    }

    /// The lanes in order of their first command, each with its commands'
    /// indices in the configured order.
    fn lane_groups(&self) -> Vec<(&str, Vec<usize>)> {
        let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
        for index in 0..self.check_commands.len() {
            let lane = self.lane_of(index);
            match groups.iter_mut().find(|(name, _)| *name == lane) {
                Some((_, indices)) => indices.push(index),
                None => groups.push((lane, vec![index])),
            }
        }
        groups
    }

    /// Give each failing command's entry its output (both streams) without
    /// libtest's passing and ignored test lines, the last
    /// [`FULL_OUTPUT_TAIL_BYTES`] of that as `output_tail`, and whether its head
    /// was cut as `output_truncated`. The dropped lines carry nothing the flake
    /// rerun reads, and a long passing suite's own `... ok` lines otherwise push
    /// the failure out of the tail (plan b142f825). The text answer stays
    /// capped; Mnemo's flake rerun reads the failing test names from this
    /// instead (plan f8088ffd step 21).
    pub fn with_full_output(mut self) -> Self {
        self.full_output = true;
        self
    }

    /// Report each command's start, output and end to `progress` while the
    /// call runs. The returned result is the same as without it.
    pub fn with_progress(mut self, progress: CheckProgressFn) -> Self {
        self.progress = Some(progress);
        self
    }

    /// Tell the observer, when there is one, about `step`.
    fn report(&self, step: CheckProgress<'_>) {
        if let Some(progress) = &self.progress {
            progress(step);
        }
    }

    /// The live-output sink the command at `index` (`None`: the npm install)
    /// runs with: the observer's [`CheckProgress::Output`], or none.
    fn output_sink(&self, index: Option<usize>) -> Option<OutputSink> {
        let progress = self.progress.clone()?;
        Some(OutputSink::new(move |_stream, text| {
            progress(CheckProgress::Output { index, text });
        }))
    }

    /// Guard the checkout's HEAD: record its branch-or-detached state and
    /// commit before the commands, compare after each one, and when a command
    /// changed it, put the checkout back and fail the whole run with an error
    /// (no per-command results), so nothing of it can be recorded as passed.
    /// Mnemo's check runs (worker, merge train, lead snapshot) turn it on: a
    /// test that runs git in an enclosing repository once switched a train
    /// checkout to `main` mid-run, and the rest of the run tested main's tree.
    pub fn with_head_guard(mut self) -> Self {
        self.head_guard = true;
        self
    }

    /// The checkout's branch-or-detached state and commit, read through the
    /// guard's git. An error means it is not a repository with a commit.
    async fn head_state(&self, cwd: &Path) -> Result<HeadState, String> {
        let commit = self.git.head(cwd).await?;
        let branch = self.git.current_branch(cwd).await?;
        Ok(HeadState { branch, commit })
    }

    /// Put `cwd`'s HEAD back to `state`: back on its branch (and that branch
    /// back on its commit) or detached at its commit. Never forced: a switch or
    /// reset that would overwrite local changes fails and says so.
    async fn restore_head(&self, cwd: &Path, state: &HeadState) -> Result<(), String> {
        match &state.branch {
            Some(branch) => {
                self.git.switch_branch(cwd, branch).await?;
                if self.git.head(cwd).await? != state.commit {
                    self.git.reset_keep(cwd, &state.commit).await?;
                }
            }
            None => self.git.switch_detach(cwd, Some(&state.commit)).await?,
        }
        Ok(())
    }

    /// When the guard is on and `before` is known, the error for a command
    /// that left HEAD anywhere else. A forward move of the same branch (a
    /// commit landed on it, so `before` is an ancestor of the new commit) is
    /// left as it is; every other move is restored first (plan be229950).
    async fn head_guard_error(
        &self,
        cwd: &Path,
        before: Option<&HeadState>,
        command: &str,
    ) -> Option<String> {
        let before = before?;
        let after = match self.head_state(cwd).await {
            Ok(after) if &after == before => return None,
            Ok(after) => {
                if let (Some(branch), true) = (&before.branch, after.branch == before.branch) {
                    let forward = self
                        .git
                        .is_ancestor(cwd, &before.commit, &after.commit)
                        .await;
                    if matches!(forward, Ok(true)) {
                        return Some(moved_forward_error(branch, &before.commit, &after.commit));
                    }
                }
                after.to_string()
            }
            Err(error) => format!("an unreadable HEAD ({error})"),
        };
        let restore = match self.restore_head(cwd, before).await {
            Ok(()) => format!("the checkout was restored to {before}"),
            Err(error) => format!("restoring the checkout to {before} failed: {error}"),
        };
        Some(head_moved_error(before, &after, command, &restore))
    }

    /// Wire the shared `[general.machine]` handle and the machine's slot
    /// directory: EVERY check command is heavy, so each one waits for a free
    /// machine slot before it spawns (plan d3336a8a step 3). The slot is taken
    /// per command, so two instances can interleave their check runs; a run
    /// with lanes ([`Self::with_lanes`]) takes one for its whole lane phase.
    pub fn with_machine(mut self, cfg: Arc<RwLock<MachineConfig>>, slots_dir: PathBuf) -> Self {
        self.machine = cfg;
        self.slots_dir = Some(slots_dir);
        self
    }

    /// The heavy-slot policy for one check command: `None` when the machine
    /// handle is not wired.
    fn heavy_slots(&self) -> Option<HeavySlots> {
        let dir = self.slots_dir.clone()?;
        let slots = self
            .machine
            .read()
            .expect("machine config lock poisoned")
            .heavy_commands;
        Some(HeavySlots::new(dir, slots))
    }

    /// The session's check commands to run, in order. Invalid entries (chained,
    /// piped, redirected, or control-character commands) are dropped exactly as
    /// `shell` drops them.
    pub fn with_check_commands(mut self, commands: Vec<String>) -> Self {
        self.check_commands = commands
            .into_iter()
            .filter_map(|command| validated_check_command(&command).map(str::to_string))
            .collect();
        self
    }

    /// Wire the shared core-operation list (mirrors `ShellTool::with_core_operations`)
    /// so a `git push` check command is refused under the configured list.
    pub fn with_core_operations(mut self, operations: Arc<RwLock<Vec<String>>>) -> Self {
        self.core_operations = operations;
        self
    }

    /// Override the limits independently (primarily for tests): `silence` is
    /// the no-output deadline (`None` disables it) and `total` the hard cap.
    pub fn with_limits(mut self, silence: Option<Duration>, total: Duration) -> Self {
        self.limits = RunLimits { silence, total };
        self
    }

    /// Whether the session configured at least one valid check command — the
    /// factory registers the tool only when it did.
    pub fn has_checks(&self) -> bool {
        !self.check_commands.is_empty()
    }

    /// Whether `command` is one of the configured core git operations, which
    /// must be refused rather than executed.
    fn is_core_git_operation(&self, command: &str) -> bool {
        let operations = self
            .core_operations
            .read()
            .expect("core_operations lock poisoned");
        command_is_core_git_op(command, &operations)
    }
}

#[async_trait]
impl Tool for RunChecksTool {
    fn name(&self) -> &str {
        "run_checks"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Agent
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::NeedsApproval
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "run_checks",
            "Run ALL of the project's check commands (`.coding/checks.toml`) in one call, from the \
             checkout root, and report one PASS/FAIL block per command with the failing lines \
             (compiler errors with file:line, failing test names) and a `N passed, M failed` \
             summary. A passing run whose files are unchanged is recorded as a check against the \
             tip; a check typed into shell counts only when it is the exact command from the \
             checkout root. Each command keeps the shell's own limits.",
            json!({
                "type": "object",
                "properties": {
                    "purpose": {
                        "type": "string",
                        "description": "Short label of what this run does (e.g. 'running the project checks'), for the UI."
                    }
                },
                "required": ["purpose"]
            }),
        )
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        if self.check_commands.is_empty() {
            return ToolResult::error(NO_CHECKS_MESSAGE);
        }
        let args: RunChecksArgs = match serde_json::from_value(args.clone()) {
            Ok(args) => args,
            Err(error) => {
                return ToolResult::error(invalid_args_error(
                    "run_checks",
                    &error,
                    &args,
                    &tool_contract::recovery_hint("purpose"),
                ))
            }
        };
        let _ = &args;
        let cwd = self.sandbox.root().to_path_buf();
        let cwd_text = cwd.display().to_string();
        let mut blocks: Vec<String> = Vec::new();
        let mut entries: Vec<Value> = Vec::new();
        let mut passed = 0usize;
        let mut failed = 0usize;
        // The guard's reference point: recorded before anything runs. A folder
        // whose HEAD cannot be read (not a repository) has nothing to guard.
        let head_before = if self.head_guard {
            self.head_state(&cwd).await.ok()
        } else {
            None
        };
        // A fresh pool checkout has no installed npm dependencies, so every npm
        // check would fail on a missing module, not on the change. Install them
        // first; the block reports the install only when it fails.
        if needs_npm_install(&cwd, &self.check_commands) {
            let slots = self.heavy_slots();
            let started = Instant::now();
            let (outcome, _) = run_command(
                NPM_INSTALL,
                &cwd,
                self.limits,
                self.output_sink(None),
                None,
                slots.as_ref(),
            )
            .await;
            if !matches!(outcome, RunOutcome::Exited { code: 0, .. }) {
                let detail = match outcome {
                    RunOutcome::Exited { code, stdout, stderr, .. } => format!(
                        "exit {code}, {}
{}",
                        seconds(started.elapsed()),
                        last_lines(
                            &combine_streams(
                                &String::from_utf8_lossy(&stdout),
                                &String::from_utf8_lossy(&stderr)
                            ),
                            FALLBACK_TAIL_LINES
                        )
                    ),
                    RunOutcome::SpawnFailed(message) => format!("could not start: {message}"),
                    _ => format!("timed out, {}", seconds(started.elapsed())),
                };
                blocks.push(format!(
                    "NOTE {NPM_INSTALL} (installing the missing npm dependencies failed: {detail})"
                ));
            }
            if let Some(error) = self
                .head_guard_error(&cwd, head_before.as_ref(), NPM_INSTALL)
                .await
            {
                return ToolResult::error(error);
            }
        }
        // Read once per call: every command of the run heals under the same
        // switch, whichever lane it is in.
        let heal = self.heal.unwrap_or_else(|| load_heal_setting(&cwd));
        let groups = self.lane_groups();
        let reports = if groups.len() > 1 {
            match self
                .run_lanes(&groups, &cwd, &cwd_text, head_before.as_ref(), heal)
                .await
            {
                Ok(reports) => reports,
                Err(error) => return ToolResult::error(error),
            }
        } else {
            let mut reports = Vec::new();
            for (index, command) in self.check_commands.iter().enumerate() {
                let env = lane_env(&cwd, self.lane_of(index));
                let mode = CommandMode {
                    probe: true,
                    slotted: true,
                    env: &env,
                    heal,
                };
                let run = match self
                    .run_one(index, command, &cwd, head_before.as_ref(), mode)
                    .await
                {
                    Ok(run) => run,
                    Err(error) => return ToolResult::error(error),
                };
                reports.push(self.command_report(command, &cwd_text, run, None));
            }
            reports
        };
        for report in reports {
            if report.passed {
                passed += 1;
            } else {
                failed += 1;
            }
            blocks.push(report.block);
            entries.push(report.entry);
        }
        let mut text = blocks.join("\n\n");
        text.push_str(&format!("\n\n{passed} passed, {failed} failed"));
        ToolResult {
            success: true,
            output: cap_tool_output(text),
            data: Some(json!({ "checks": entries })),
        }
    }
}

impl RunChecksTool {
    /// Run the command at `index`: refuse a core git operation, otherwise run
    /// it as `mode` says, tell the observer about its start and end, and guard
    /// HEAD after it. `Err` is the head guard's error, which fails the run.
    async fn run_one(
        &self,
        index: usize,
        command: &str,
        cwd: &Path,
        head_before: Option<&HeadState>,
        mode: CommandMode<'_>,
    ) -> Result<CommandRun, String> {
        self.report(CheckProgress::CommandStarted { index, command });
        if self.is_core_git_operation(command) {
            self.report(CheckProgress::CommandFinished {
                index,
                command,
                passed: false,
                elapsed: Duration::ZERO,
            });
            return Ok(CommandRun::Refused);
        }
        // The tree probe brackets the RUN, not the whole call: `content_tree`
        // copies the index and writes nothing into the checkout, so the two
        // hashes describe exactly what the command changed.
        let tree_before = if mode.probe {
            Some(content_tree(cwd).await.unwrap_or_default())
        } else {
            None
        };
        // Every check command is heavy (plan d3336a8a step 3): it waits for
        // one of the machine's slots, held for exactly this command, unless a
        // lane phase holds one slot for all of its commands.
        let slots = if mode.slotted {
            self.heavy_slots()
        } else {
            None
        };
        let started = Instant::now();
        let first = run_command_with_env(
            command,
            cwd,
            self.limits,
            self.output_sink(Some(index)),
            None,
            slots.as_ref(),
            mode.env,
        )
        .await;
        let first_elapsed = started.elapsed();
        let first_waited = first.1;
        // The guard looks after the first attempt, before anything is healed
        // or run again: a command that moved HEAD fails the run as it always
        // did.
        if let Some(error) = self.head_guard_error(cwd, head_before, command).await {
            self.report(CheckProgress::CommandFinished {
                index,
                command,
                passed: matches!(first.0, RunOutcome::Exited { code: 0, .. }),
                elapsed: first_elapsed,
            });
            return Err(error);
        }
        // A cargo command that failed with a broken incremental cache is
        // cleaned and run once more (plan ebcbdbef). The retry runs in this
        // command's own lane and slot handling: the same environment, the same
        // live output, and a slot of its own only when this command holds one
        // (a lane run's phase slot stays held through the heal's own cargo
        // calls, which take none).
        let retried = AtomicBool::new(false);
        let HealedAttempt {
            result: (outcome, last_waited),
            note,
        } = run_with_heal(
            HealTarget {
                host: self.heal_host.as_ref(),
                enabled: mode.heal,
                command,
                cwd,
                env: mode.env,
            },
            first,
            outcome_view,
            || async {
                retried.store(true, Ordering::SeqCst);
                self.report(CheckProgress::Output {
                    index: Some(index),
                    text: HEAL_RETRY_PROGRESS,
                });
                run_command_with_env(
                    command,
                    cwd,
                    self.limits,
                    self.output_sink(Some(index)),
                    None,
                    slots.as_ref(),
                    mode.env,
                )
                .await
            },
        )
        .await;
        let retried = retried.load(Ordering::SeqCst);
        // The run counts from the first start to the end of the retry, and
        // waited for a slot once per attempt.
        let (elapsed, waited) = if retried {
            (started.elapsed(), first_waited + last_waited)
        } else {
            (first_elapsed, last_waited)
        };
        self.report(CheckProgress::CommandFinished {
            index,
            command,
            passed: matches!(outcome, RunOutcome::Exited { code: 0, .. }),
            elapsed,
        });
        if retried {
            if let Some(error) = self.head_guard_error(cwd, head_before, command).await {
                return Err(error);
            }
        }
        let trees = match tree_before {
            Some(before) => Some((before, content_tree(cwd).await.unwrap_or_default())),
            None => None,
        };
        Ok(CommandRun::Ran {
            outcome,
            elapsed,
            waited,
            trees,
            heal_note: note.map(|note| one_line(&note)),
        })
    }

    /// Run the lanes at the same time under one heavy slot, each lane's
    /// commands in order, and return the reports in the configured order.
    /// `Err` is a head guard's error: the other lanes' futures are dropped,
    /// which kills their commands' process trees (`run_command`'s tree guard).
    async fn run_lanes(
        &self,
        groups: &[(&str, Vec<usize>)],
        cwd: &Path,
        cwd_text: &str,
        head_before: Option<&HeadState>,
        heal: bool,
    ) -> Result<Vec<CommandReport>, String> {
        // ONE slot for the whole phase: per-command slots would serialize the
        // lanes again, and waiting for a slot inside a lane could deadlock
        // against the slot the check run leaves to the workers.
        let phase_slot = match self.heavy_slots() {
            Some(slots) => {
                let progress = self.progress.clone();
                slots
                    .acquire(move |in_use| {
                        if let Some(progress) = &progress {
                            let text = format!(
                                "waiting for a build slot ({in_use} in use on this machine)...\n"
                            );
                            progress(CheckProgress::Output {
                                index: None,
                                text: &text,
                            });
                        }
                    })
                    .await
            }
            None => SlotGuard::none(),
        };
        // Concurrent commands cannot be told apart in the tree, so the probe
        // brackets the whole phase: a change marks every passing command.
        let tree_before = content_tree(cwd).await.unwrap_or_default();
        let lanes = groups.iter().map(|(lane, indices)| {
            let env = lane_env(cwd, lane);
            async move {
                let mut runs = Vec::new();
                for &index in indices {
                    let mode = CommandMode {
                        probe: false,
                        slotted: false,
                        env: &env,
                        heal,
                    };
                    let command = &self.check_commands[index];
                    let run = self.run_one(index, command, cwd, head_before, mode).await?;
                    runs.push((index, run));
                }
                Ok::<_, String>(runs)
            }
        });
        let finished = futures::future::try_join_all(lanes).await?;
        let tree_after = content_tree(cwd).await.unwrap_or_default();
        let mut ordered: Vec<Option<CommandRun>> =
            (0..self.check_commands.len()).map(|_| None).collect();
        for (index, run) in finished.into_iter().flatten() {
            ordered[index] = Some(run);
        }
        let mut reports = Vec::new();
        for (index, run) in ordered.into_iter().enumerate() {
            let Some(run) = run else { continue };
            reports.push(self.command_report(
                &self.check_commands[index],
                cwd_text,
                run,
                Some((&tree_before, &tree_after)),
            ));
        }
        // The phase's slot wait is said once, on the first command's block.
        if let (Some(note), Some(first)) = (wait_note(phase_slot.waited()), reports.first_mut()) {
            first.block.push('\n');
            first.block.push_str(&note);
        }
        Ok(reports)
    }

    /// The block and entry of one command's run. `lane_trees` is the lane
    /// phase's probe, for a run that measured none of its own.
    fn command_report(
        &self,
        command: &str,
        cwd_text: &str,
        run: CommandRun,
        lane_trees: Option<(&str, &str)>,
    ) -> CommandReport {
        let (outcome, elapsed, waited, trees, heal_note) = match run {
            CommandRun::Refused => {
                return CommandReport {
                    block: format!("FAIL {command} (refused: core git operation)"),
                    entry: json!({
                        "command": command,
                        "exit_code": Value::Null,
                        "tree_before": "",
                        "tree_after": "",
                        "cwd": cwd_text,
                    }),
                    passed: false,
                }
            }
            CommandRun::Ran {
                outcome,
                elapsed,
                waited,
                trees,
                heal_note,
            } => (outcome, elapsed, waited, trees, heal_note),
        };
        let (tree_before, tree_after) = match (trees, lane_trees) {
            (Some(trees), _) => trees,
            (None, Some((before, after))) => (before.to_string(), after.to_string()),
            (None, None) => (String::new(), String::new()),
        };
        let (exit_code, mut headline, combined) = match outcome {
            RunOutcome::Exited {
                code,
                stdout,
                stderr,
                ..
            } => {
                let stdout = String::from_utf8_lossy(&stdout);
                let stderr = String::from_utf8_lossy(&stderr);
                (
                    Some(i64::from(code)),
                    format!("exit {code}, {}", seconds(elapsed)),
                    combine_streams(&stdout, &stderr),
                )
            }
            RunOutcome::SilenceTimeout { stdout, stderr, .. } => {
                let stdout = String::from_utf8_lossy(&stdout);
                let stderr = String::from_utf8_lossy(&stderr);
                (
                    None,
                    format!("silence timeout, {}", seconds(elapsed)),
                    combine_streams(&stdout, &stderr),
                )
            }
            RunOutcome::TotalTimeout { stdout, stderr, .. } => {
                let stdout = String::from_utf8_lossy(&stdout);
                let stderr = String::from_utf8_lossy(&stderr);
                (
                    None,
                    format!("hard cap, {}", seconds(elapsed)),
                    combine_streams(&stdout, &stderr),
                )
            }
            RunOutcome::SpawnFailed(message) => {
                (None, format!("could not start: {message}"), String::new())
            }
        };
        // What the heal did rides in the headline, so the notice, the recorded
        // check detail and the Checks view say so without a field of their own.
        if let Some(note) = &heal_note {
            headline.push_str("; ");
            headline.push_str(note);
        }
        let passed = exit_code == Some(0);
        let mut block = if passed {
            format!("PASS {command} ({headline})")
        } else {
            format!("FAIL {command} ({headline})")
        };
        // Only a PASSING run can be recorded at all, so only a passing run
        // needs the note that its tree keeps it out of the records.
        if passed && !tree_before.is_empty() && !tree_before.eq(&tree_after) {
            block.push_str(" - changed files; not recorded");
        }
        if !passed {
            if let Some(diagnostics) = diagnostics_block(&combined) {
                block.push('\n');
                block.push_str(&diagnostics);
            }
        }
        // Plan d3336a8a step 3: a check that queued behind another
        // instance's build says how long it waited.
        if let Some(note) = wait_note(waited) {
            block.push('\n');
            block.push_str(&note);
        }
        let mut entry = json!({
            "command": command,
            "exit_code": exit_code,
            "tree_before": tree_before,
            "tree_after": tree_after,
            "cwd": cwd_text,
            "tests": tests_summary(&combined),
        });
        if self.full_output && !passed {
            let kept = without_passing_test_lines(&combined);
            let (tail, truncated) = output_tail(&kept);
            entry["output_tail"] = json!(tail);
            entry["output_truncated"] = json!(truncated);
        }
        if let Some(note) = heal_note {
            entry["healed"] = json!(note);
        }
        CommandReport {
            block,
            entry,
            passed,
        }
    }
}

/// An attempt's exit code and combined output, as the heal reads them: the
/// WHOLE output of both streams, because the incremental-session marker is
/// printed early and the link error late. A timeout and a command that could
/// not start have no exit code, so they never heal.
fn outcome_view(attempt: &(RunOutcome, Duration)) -> (Option<i32>, String) {
    match &attempt.0 {
        RunOutcome::Exited {
            code,
            stdout,
            stderr,
            ..
        } => (
            Some(*code),
            combine_streams(
                &String::from_utf8_lossy(stdout),
                &String::from_utf8_lossy(stderr),
            ),
        ),
        _ => (None, String::new()),
    }
}

/// `text` on one line: a headline never spans lines, so a heal failure that
/// quotes cargo's multi-line error is folded before it joins one.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The environment a command of `lane` adds: nothing for [`MAIN_LANE`],
/// otherwise its own `CARGO_TARGET_DIR`, `<checkout>/target/lane-<name>`.
fn lane_env(cwd: &Path, lane: &str) -> Vec<(&'static str, PathBuf)> {
    if lane == MAIN_LANE {
        return Vec::new();
    }
    vec![(CARGO_TARGET_DIR, lane_target_dir(cwd, lane))]
}

/// `<checkout>/target/lane-<name>`, without Windows' verbatim `\\?\` prefix
/// (the sandbox root is canonical), which some build tools cannot take.
fn lane_target_dir(cwd: &Path, lane: &str) -> PathBuf {
    let text = cwd.to_string_lossy();
    let root = match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with(r"UNC\") => PathBuf::from(rest),
        _ => cwd.to_path_buf(),
    };
    root.join("target").join(format!("lane-{lane}"))
}

/// The install a checkout without its npm dependencies gets before its npm
/// checks run.
const NPM_INSTALL: &str = "npm ci --no-audit --no-fund";

/// Whether `cwd` must install its npm dependencies before `commands` run: some
/// command runs npm, the checkout has a `package-lock.json`, and npm's own
/// record of the last install (`node_modules/.package-lock.json`) is missing
/// or older than that lockfile. A pool checkout keeps `node_modules/` between
/// workers, so a warm pool skips the install.
fn needs_npm_install(cwd: &Path, commands: &[String]) -> bool {
    let runs_npm = commands
        .iter()
        .any(|command| command.split_whitespace().next() == Some("npm"));
    if !runs_npm {
        return false;
    }
    let modified = |path: PathBuf| std::fs::metadata(path).and_then(|meta| meta.modified()).ok();
    let Some(lockfile) = modified(cwd.join("package-lock.json")) else {
        return false;
    };
    match modified(cwd.join("node_modules").join(".package-lock.json")) {
        Some(installed) => installed < lockfile,
        None => true,
    }
}

/// A run time as a block shows it: `0.4s`, `12.3s`.
fn seconds(elapsed: Duration) -> String {
    format!("{:.1}s", elapsed.as_secs_f64())
}

/// The rank a diagnostic line belongs to (plan 3d167bca). The tiers are
/// emitted in this order BEFORE the [`MAX_DIAGNOSTIC_LINES`] cap applies, so a
/// wall of warnings can never push a failing test's name out of the summary.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DiagnosticTier {
    /// A failing test, its panic, and the other marks a test failure leaves.
    Failure,
    /// An `error`-level diagnostic: rustc's, a check tool's.
    Error,
    /// A `warning`-level diagnostic: the first thing the cap may drop.
    Warning,
}

/// One diagnostic line of a FAIL block, with the tier that ranks it.
struct DiagnosticLine {
    /// The line as the output printed it.
    text: String,
    /// The tier it is emitted in.
    tier: DiagnosticTier,
}

impl DiagnosticLine {
    /// `text` at `tier`.
    fn new(text: &str, tier: DiagnosticTier) -> Self {
        Self {
            text: text.to_string(),
            tier,
        }
    }
}

/// The failure detail for a FAIL block: the highest-ranked
/// [`MAX_DIAGNOSTIC_LINES`] matched diagnostic lines, or — when nothing matched
/// — the last [`FALLBACK_TAIL_LINES`] lines of the raw output. `None` when the
/// output is empty.
fn diagnostics_block(text: &str) -> Option<String> {
    let mut matched = diagnostic_lines(text);
    if !matched.is_empty() {
        let total = matched.len();
        // Rank BEFORE the cap (plan 3d167bca): `sort_by_key` is stable, so lines
        // of one tier keep their order of appearance in the output.
        matched.sort_by_key(|line| line.tier);
        let mut lines: Vec<String> = matched
            .into_iter()
            .take(MAX_DIAGNOSTIC_LINES)
            .map(|line| line.text)
            .collect();
        if total > MAX_DIAGNOSTIC_LINES {
            let dropped = total - MAX_DIAGNOSTIC_LINES;
            if let Some(last) = lines.last_mut() {
                *last = format!("... ({dropped} more diagnostic lines)");
            }
        }
        return Some(lines.join("\n"));
    }
    let tail = last_lines(text, FALLBACK_TAIL_LINES);
    (!tail.trim().is_empty()).then_some(tail)
}

/// What libtest printed in `text`: the names of the tests it printed as
/// `test <name> ... ok` (a name with whitespace, a doctest's, is left out) and
/// the sums of the `N passed` and `N failed` counts of its `test result:` lines.
fn tests_summary(text: &str) -> Value {
    let mut ok: Vec<&str> = Vec::new();
    let (mut passed, mut failed) = (0u64, 0u64);
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line
            .strip_prefix("test ")
            .and_then(|rest| rest.strip_suffix(" ... ok"))
        {
            if !name.is_empty() && !name.contains(char::is_whitespace) {
                ok.push(name);
            }
        } else if line.starts_with("test result:") {
            for part in line.split(';') {
                let words: Vec<&str> = part.split_whitespace().collect();
                if let [.., count, word] = words.as_slice() {
                    let Ok(count) = count.parse::<u64>() else {
                        continue;
                    };
                    match *word {
                        "passed" => passed += count,
                        "failed" => failed += count,
                        _ => {}
                    }
                }
            }
        }
    }
    json!({"ok": ok, "passed": passed, "failed": failed})
}

/// Every diagnostic line in `text`, in order of appearance, each with the tier
/// that ranks it.
///
/// The failure tier is a failing cargo test (`test <name> ... FAILED`), the
/// test names under a `failures:` marker, a `---- <name> stdout ----` section
/// header, a `panicked at` line with the message below it, and a jest/vitest
/// failure line (`FAIL <file>`, `✗`/`×`). A svelte-check `Error:` line with the
/// `file:line:col` printed above it is the error tier, like a `rustc`/clippy
/// `error` header with the ` --> line` that follows it; their `warning`
/// header is the warning tier.
///
/// Git's line-ending chatter is never a diagnostic (plan 3d167bca): every
/// `git add` on a Windows checkout warns about CRLF, and those lines used to
/// take every slot of a failing test run's summary.
fn diagnostic_lines(text: &str) -> Vec<DiagnosticLine> {
    let lines: Vec<&str> = text.lines().collect();
    let mut matched: Vec<DiagnosticLine> = Vec::new();
    // Set by a `failures:` marker: the indented names under it are the failing
    // tests, and a blank line (or the next unindented line) ends the list.
    let mut in_failures = false;
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim_start();
        if is_git_crlf_noise(trimmed) {
            index += 1;
            continue;
        }
        if trimmed == "failures:" {
            in_failures = true;
            matched.push(DiagnosticLine::new(line, DiagnosticTier::Failure));
            index += 1;
            continue;
        }
        if in_failures {
            if trimmed.is_empty() {
                in_failures = false;
            } else if line.starts_with(char::is_whitespace) {
                matched.push(DiagnosticLine::new(line, DiagnosticTier::Failure));
                index += 1;
                continue;
            } else {
                in_failures = false;
            }
        }
        if let Some(tier) = rustc_header_tier(trimmed) {
            matched.push(DiagnosticLine::new(line, tier));
            // rustc prints the location on one of the next two lines.
            for candidate in lines.iter().skip(index + 1).take(2) {
                if candidate.trim_start().starts_with("-->") {
                    matched.push(DiagnosticLine::new(candidate, tier));
                    break;
                }
            }
        } else if is_failing_test(trimmed)
            || trimmed.starts_with("test result: FAILED")
            || is_js_failure(trimmed)
            || is_test_section_header(trimmed)
        {
            matched.push(DiagnosticLine::new(line, DiagnosticTier::Failure));
        } else if trimmed.contains("panicked at") {
            matched.push(DiagnosticLine::new(line, DiagnosticTier::Failure));
            // The panic message is the line under the `panicked at` one.
            if let Some(message) = lines.get(index + 1) {
                if !message.trim().is_empty() {
                    matched.push(DiagnosticLine::new(message, DiagnosticTier::Failure));
                    index += 1;
                }
            }
        } else if trimmed.starts_with("Error:") {
            // svelte-check prints `path:line:col` on the line above the error.
            if let Some(previous) = index.checked_sub(1).map(|previous| lines[previous]) {
                if looks_like_location(previous.trim()) {
                    matched.push(DiagnosticLine::new(previous, DiagnosticTier::Error));
                }
            }
            matched.push(DiagnosticLine::new(line, DiagnosticTier::Error));
        }
        index += 1;
    }
    matched
}

/// The diagnostic tier of a `rustc`/clippy header: `error: ...`,
/// `error[E0425]: ...` is an error, `warning: ...`, `warning[...]: ...` a
/// warning. `None` when the line is neither.
fn rustc_header_tier(line: &str) -> Option<DiagnosticTier> {
    [
        ("error", DiagnosticTier::Error),
        ("warning", DiagnosticTier::Warning),
    ]
    .into_iter()
    .find_map(|(prefix, tier)| {
        line.strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with(':') || rest.starts_with('['))
            .then_some(tier)
    })
}

/// Git's line-ending chatter — the two phrasings a `git add` prints on a
/// checkout with CRLF conversion — which is never a diagnostic.
fn is_git_crlf_noise(line: &str) -> bool {
    line.starts_with("warning: in the working copy of '")
        || line.starts_with("warning: LF will be replaced by CRLF")
}

/// A cargo test section header: `---- <name> stdout ----`.
fn is_test_section_header(line: &str) -> bool {
    line.starts_with("---- ") && line.ends_with(" ----")
}

/// A failing cargo test line: `test <name> ... FAILED` (the `test result:`
/// summary is not a name).
fn is_failing_test(line: &str) -> bool {
    line.starts_with("test ") && line.ends_with("FAILED") && !line.starts_with("test result")
}

/// A jest/vitest failure line.
fn is_js_failure(line: &str) -> bool {
    line.starts_with("FAIL ") || line.contains('✗') || line.contains('×')
}

/// Whether `line` is a `path:line:col` location (what svelte-check prints
/// above its `Error:` line).
fn looks_like_location(line: &str) -> bool {
    let mut parts = line.rsplit(':');
    let column = parts.next().map(str::trim);
    let number = parts.next().map(str::trim);
    let numeric = |part: Option<&str>| {
        part.is_some_and(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
    };
    numeric(number) && numeric(column)
}

/// The last `count` lines of `text`, joined with newlines.
fn last_lines(text: &str, count: usize) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    if lines.len() > count {
        lines.drain(..lines.len() - count);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use crate::project::git_ops::head_state;

    fn commands(list: &[&str]) -> Vec<String> {
        list.iter().map(|command| command.to_string()).collect()
    }

    /// Regression: a fresh pool checkout had no `node_modules`, so every npm
    /// check failed on a missing module and blocked the merge.
    #[test]
    fn a_checkout_without_installed_npm_dependencies_needs_an_install() {
        let dir = TempDir::new().unwrap();
        let npm = commands(&["cargo test", "npm test --workspace app"]);
        // No lockfile: nothing to install from.
        assert!(!needs_npm_install(dir.path(), &npm));
        std::fs::write(dir.path().join("package-lock.json"), "{}").unwrap();
        assert!(needs_npm_install(dir.path(), &npm), "never installed");
        // No npm command: the install is not this run's business.
        assert!(!needs_npm_install(dir.path(), &commands(&["cargo test"])));
        assert!(!needs_npm_install(dir.path(), &commands(&["cargo test --features npm"])));
        let record = dir.path().join("node_modules").join(".package-lock.json");
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, "{}").unwrap();
        let lockfile = std::fs::File::options()
            .write(true)
            .open(dir.path().join("package-lock.json"))
            .unwrap();
        let now = std::time::SystemTime::now();
        lockfile.set_modified(now - Duration::from_secs(60)).unwrap();
        assert!(!needs_npm_install(dir.path(), &npm), "a warm pool skips it");
        // The lockfile changed after the last install: install again.
        lockfile.set_modified(now + Duration::from_secs(60)).unwrap();
        assert!(needs_npm_install(dir.path(), &npm), "stale install");
    }

    fn tool_in(root: &Path) -> RunChecksTool {
        let sandbox = Sandbox::new(root.to_path_buf()).expect("sandbox");
        RunChecksTool::new(sandbox)
    }

    /// A committed git checkout: `content_tree` needs a real index.
    fn git_repo(root: &Path) {
        fn git(root: &Path, args: &[&str]) {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .expect("run git");
            assert!(status.success(), "git {args:?} failed");
        }
        git(root, &["init", "--quiet"]);
        std::fs::write(root.join("tracked.txt"), "one\n").expect("tracked file");
        git(root, &["add", "tracked.txt"]);
        git(
            root,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--quiet",
                "-m",
                "initial",
            ],
        );
    }

    /// The checkout root as the result's `cwd` canonicalizes to it.
    fn checkout(dir: &TempDir) -> PathBuf {
        dir.path().canonicalize().expect("canonical checkout")
    }

    /// The progress observer hears each command start, its output and its end,
    /// in order, and the result is the same as without it.
    #[tokio::test]
    async fn progress_reports_each_command_and_its_output() {
        let dir = tempfile::tempdir().expect("temp dir");
        git_repo(dir.path());
        let heard = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let sink = heard.clone();
        let commands = vec!["git --version".to_string(), "git status --short".to_string()];
        let tool = tool_in(dir.path())
            .with_check_commands(commands.clone())
            .with_progress(Arc::new(move |step| {
                let line = match step {
                    CheckProgress::CommandStarted { index, command } => format!("start {index} {command}"),
                    CheckProgress::Output { text, .. } => format!("output {text}"),
                    CheckProgress::CommandFinished { index, passed, .. } => format!("end {index} {passed}"),
                };
                sink.lock().expect("heard").push(line);
            }));

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        assert!(result.output.contains("2 passed, 0 failed"), "{}", result.output);
        let heard = heard.lock().expect("heard").clone();
        let marks: Vec<&String> = heard.iter().filter(|line| !line.starts_with("output ")).collect();
        assert_eq!(
            marks,
            vec!["start 0 git --version", "end 0 true", "start 1 git status --short", "end 1 true"]
        );
        let version_output = heard
            .iter()
            .position(|line| line.starts_with("output ") && line.contains("git version"))
            .expect("the first command's output streamed");
        assert!(version_output > 0 && version_output < heard.iter().position(|l| l == "end 0 true").unwrap());
    }

    #[tokio::test]
    async fn reports_pass_and_fail_per_command() {
        let dir = tempfile::tempdir().expect("temp dir");
        git_repo(dir.path());
        std::fs::create_dir_all(dir.path().join("src")).expect("src dir");
        std::fs::write(
            dir.path().join("src/a.rs"),
            "fn main() {\n    // the failure is on the next line\n    missing_value\n}\n",
        )
        .expect("broken source");
        let tool = tool_in(dir.path())
            .with_check_commands(vec!["rustc src/a.rs".to_string(), "git status".to_string()]);

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        assert!(
            result.success,
            "the tool itself ran, so the call succeeds: {}",
            result.output
        );
        assert!(
            result.output.contains("FAIL rustc src/a.rs (exit 1, "),
            "{}",
            result.output
        );
        assert!(
            result.output.contains("PASS git status (exit 0, "),
            "{}",
            result.output
        );
        assert!(
            result.output.contains("error[E0425]"),
            "the compiler header is missing: {}",
            result.output
        );
        assert!(
            result.output.replace('\\', "/").contains("src/a.rs:3:5"),
            "the location line is missing: {}",
            result.output
        );
        assert!(
            result.output.contains("1 passed, 1 failed"),
            "{}",
            result.output
        );

        let data = result.data.expect("data");
        let checks = data["checks"].as_array().expect("checks array");
        assert_eq!(checks.len(), 2, "{data}");
        assert_eq!(checks[0]["command"], json!("rustc src/a.rs"));
        assert_eq!(checks[0]["exit_code"], json!(1));
        assert_eq!(checks[1]["command"], json!("git status"));
        assert_eq!(checks[1]["exit_code"], json!(0));
        assert_eq!(checks[1]["tree_before"], checks[1]["tree_after"], "{data}");
        assert!(
            !checks[1]["tree_before"]
                .as_str()
                .expect("tree_before")
                .is_empty(),
            "{data}"
        );
        for entry in checks {
            let cwd = PathBuf::from(entry["cwd"].as_str().expect("cwd"));
            assert_eq!(cwd.canonicalize().expect("canonical cwd"), checkout(&dir));
        }
    }

    /// A cargo-test failure names the failing tests: the `test ... FAILED`
    /// line and the names under `failures:`. Pinned on a fixture because a
    /// real `cargo test` invocation cannot be an allow-listed check command —
    /// a compound line is rejected by `validated_check_command`.
    #[test]
    fn failing_test_names_are_listed() {
        let text = "running 2 tests\n\
                    test ok_case ... ok\n\
                    test module::broken ... FAILED\n\
                    \n\
                    failures:\n\
                    \n\
                    ---- module::broken stdout ----\n\
                    thread 'module::broken' panicked at src/lib.rs:9:5\n\
                    \n\
                    failures:\n\
                    \x20   module::broken\n\
                    \n\
                    test result: FAILED. 1 passed; 1 failed\n";
        let block = diagnostics_block(text).expect("diagnostics");
        assert!(block.contains("test module::broken ... FAILED"), "{block}");
        assert!(
            block.contains("    module::broken"),
            "the failure name is missing: {block}"
        );
    }

    /// Regression (plan 3d167bca): the checks run real git, whose CRLF
    /// warnings filled every diagnostic slot on a Windows checkout, so a
    /// failing test's name never reached the summary and every failure needed
    /// a manual rerun to identify.
    #[test]
    fn failing_tests_outrank_git_warnings_in_the_summary() {
        let mut text = String::new();
        for index in 0..30 {
            text.push_str(&format!(
                "warning: in the working copy of 'tracked{index}.txt', LF will be \
                 replaced by CRLF the next time Git touches it\n"
            ));
        }
        text.push_str(
            "test a::b ... FAILED\n\
             \n\
             failures:\n\
             \n\
             ---- a::b stdout ----\n\
             thread 'a::b' panicked at src/x.rs:1:2:\n\
             assertion `left == right` failed\n\
             \n\
             failures:\n\
             \x20   a::b\n\
             \x20   c::d\n\
             \n\
             test result: FAILED. 0 passed; 2 failed\n",
        );

        let block = diagnostics_block(&text).expect("diagnostics");

        assert!(block.contains("test a::b ... FAILED"), "{block}");
        assert!(
            block.contains("    a::b"),
            "the first failing name is missing: {block}"
        );
        assert!(
            block.contains("    c::d"),
            "the second failing name is missing: {block}"
        );
        assert!(
            block.contains("src/x.rs:1:2"),
            "the panic location is missing: {block}"
        );
        assert!(
            block.contains("assertion `left == right` failed"),
            "the panic message is missing: {block}"
        );
        assert!(
            block
                .lines()
                .all(|line| !line.contains("in the working copy of")),
            "git's CRLF noise took a slot: {block}"
        );
    }

    /// Decision 1 (plan 3d167bca): a compiler error outranks a warning whichever
    /// came first, so a wall of warnings can never bury the error.
    #[test]
    fn rustc_errors_come_before_warnings() {
        let mut text = String::new();
        for index in 0..MAX_DIAGNOSTIC_LINES {
            text.push_str(&format!("warning: unused variable `value{index}`\n"));
        }
        text.push_str(
            "error[E0425]: cannot find value `missing` in this scope\n\
             --> src/a.rs:3:5\n",
        );

        let block = diagnostics_block(&text).expect("diagnostics");
        let lines: Vec<&str> = block.lines().collect();

        assert!(lines[0].starts_with("error[E0425]"), "{block}");
        assert!(
            lines[1].contains("--> src/a.rs:3:5"),
            "the error's location does not follow it: {block}"
        );
    }

    /// Decision 2 (plan 3d167bca): both of git's line-ending phrasings are
    /// noise, never a diagnostic.
    #[test]
    fn git_crlf_warnings_are_not_diagnostics() {
        let text = "warning: in the working copy of 'tracked.txt', LF will be \
                    replaced by CRLF the next time Git touches it\n\
                    warning: LF will be replaced by CRLF in tracked.txt.\n\
                    error: the only real diagnostic\n";

        let block = diagnostics_block(text).expect("diagnostics");

        assert_eq!(block, "error: the only real diagnostic");
    }

    #[tokio::test]
    async fn no_checks_configured_is_an_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        let result = tool_in(dir.path())
            .execute(json!({ "purpose": "run the checks" }))
            .await;
        assert!(!result.success, "{}", result.output);
        assert!(
            result
                .output
                .contains("no checks configured: add commands to .coding/checks.toml"),
            "{}",
            result.output
        );
        // A list whose every entry is ineligible (a chained command) is the
        // same state: nothing to record, nothing to run.
        let chained =
            tool_in(dir.path()).with_check_commands(vec!["git status; echo done".to_string()]);
        assert!(!chained.has_checks());
        let result = chained
            .execute(json!({ "purpose": "run the checks" }))
            .await;
        assert!(!result.success, "{}", result.output);
    }

    #[tokio::test]
    async fn a_check_that_changes_the_tree_is_marked() {
        let dir = tempfile::tempdir().expect("temp dir");
        git_repo(dir.path());
        let command = "git config --file tracked.txt test.value changed";
        let tool = tool_in(dir.path()).with_check_commands(vec![command.to_string()]);

        let result = tool.execute(json!({ "purpose": "change the tree" })).await;

        assert!(result.success, "{}", result.output);
        assert!(result.output.contains("PASS"), "{}", result.output);
        assert!(
            result.output.contains("changed files; not recorded"),
            "{}",
            result.output
        );
        let data = result.data.expect("data");
        let entry = &data["checks"][0];
        assert_ne!(entry["tree_before"], entry["tree_after"], "{data}");
    }

    /// A check command that IS a core git operation is refused, never run —
    /// otherwise a `git push` entry in `.coding/checks.toml` would bypass the
    /// gate `shell` raises — and the other checks still run.
    #[tokio::test]
    async fn a_core_git_op_check_is_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        git_repo(dir.path());
        let tool = tool_in(dir.path())
            .with_check_commands(vec!["git push".to_string(), "git status".to_string()])
            .with_core_operations(Arc::new(RwLock::new(vec!["push".to_string()])));

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        assert!(result.success, "{}", result.output);
        assert!(
            result
                .output
                .contains("FAIL git push (refused: core git operation)"),
            "{}",
            result.output
        );
        assert!(
            result.output.contains("PASS git status (exit 0, "),
            "the remaining check still ran: {}",
            result.output
        );
        assert!(
            result.output.contains("1 passed, 1 failed"),
            "{}",
            result.output
        );
        let data = result.data.expect("data");
        let refused = &data["checks"][0];
        assert_eq!(refused["command"], json!("git push"));
        assert!(
            refused["exit_code"].is_null(),
            "a refused check never exits: {data}"
        );
    }

    fn lanes(list: &[&str]) -> Vec<String> {
        commands(list)
    }

    /// Every output chunk the observer heard, with its command index.
    type Heard = Arc<std::sync::Mutex<Vec<(Option<usize>, String)>>>;

    /// An observer that keeps every output chunk with its index.
    fn output_recorder() -> (Heard, CheckProgressFn) {
        let heard: Heard = Arc::default();
        let sink = heard.clone();
        let progress: CheckProgressFn = Arc::new(move |step| {
            if let CheckProgress::Output { index, text } = step {
                sink.lock().expect("heard").push((index, text.to_string()));
            }
        });
        (heard, progress)
    }

    /// Everything the command at `index` printed.
    fn printed(heard: &Heard, index: Option<usize>) -> String {
        heard
            .lock()
            .expect("heard")
            .iter()
            .filter(|(at, _)| *at == index)
            .map(|(_, text)| text.as_str())
            .collect()
    }

    /// Commands in different lanes run at the same time: the second command
    /// starts at least half a second before the first of two ~1.5 s commands
    /// ends (run one after another, it would start after). Measured between
    /// the commands' own starts and ends, so the run's tree probes and a loaded
    /// machine's slow shell start cannot fail it.
    #[tokio::test]
    async fn lanes_run_at_the_same_time() {
        let dir = tempfile::tempdir().expect("temp dir");
        let sleep = crate::tool::agent::shell::test_sleep;
        let marks: Arc<std::sync::Mutex<Vec<(bool, Instant)>>> = Arc::default();
        let sink = marks.clone();
        let tool = tool_in(dir.path())
            .with_check_commands(vec![
                sleep(Duration::from_millis(1500)),
                sleep(Duration::from_millis(1501)),
            ])
            .with_lanes(lanes(&["main", "other"]))
            .with_progress(Arc::new(move |step| {
                let start = match step {
                    CheckProgress::CommandStarted { .. } => true,
                    CheckProgress::CommandFinished { .. } => false,
                    CheckProgress::Output { .. } => return,
                };
                sink.lock().expect("marks").push((start, Instant::now()));
            }));

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        assert!(result.output.contains("2 passed, 0 failed"), "{}", result.output);
        let marks = marks.lock().expect("marks").clone();
        let last_start = marks.iter().filter(|(start, _)| *start).map(|(_, at)| *at).max();
        let first_end = marks.iter().filter(|(start, _)| !*start).map(|(_, at)| *at).min();
        let (Some(last_start), Some(first_end)) = (last_start, first_end) else {
            panic!("both commands start and end: {marks:?}");
        };
        assert!(
            last_start + Duration::from_millis(500) < first_end,
            "the second command started {:?} after the first ended",
            last_start.saturating_duration_since(first_end)
        );
    }

    /// A non-main lane builds in `<checkout>/target/lane-<name>`; the main
    /// lane inherits the environment unchanged.
    #[tokio::test]
    async fn a_lane_command_gets_its_lane_target_dir() {
        let dir = tempfile::tempdir().expect("temp dir");
        let print = crate::tool::agent::shell::test_print_env("CARGO_TARGET_DIR");
        let (heard, progress) = output_recorder();
        let tool = tool_in(dir.path())
            .with_check_commands(vec![print.clone(), print])
            .with_lanes(lanes(&["x", "main"]))
            .with_progress(progress);

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        assert!(result.output.contains("2 passed, 0 failed"), "{}", result.output);
        let expected = lane_target_dir(&checkout(&dir), "x");
        assert!(!expected.to_string_lossy().starts_with(r"\\?\"), "{expected:?}");
        assert!(expected.ends_with(Path::new("target").join("lane-x")), "{expected:?}");
        let lane = printed(&heard, Some(0));
        assert!(
            lane.contains(&format!("[{}]", expected.display())),
            "lane x printed {lane:?}, expected {expected:?}"
        );
        let main = printed(&heard, Some(1));
        assert!(main.contains('[') && !main.contains("lane-"), "main printed {main:?}");
    }

    /// Blocks and entries follow the configured order, not the finish order.
    #[tokio::test]
    async fn lane_reports_keep_the_configured_order() {
        let dir = tempfile::tempdir().expect("temp dir");
        let slow = crate::tool::agent::shell::test_sleep(Duration::from_millis(800));
        let tool = tool_in(dir.path())
            .with_check_commands(vec![slow.clone(), "git --version".to_string()])
            .with_lanes(lanes(&["slow", "fast"]));

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        let slow_block = result.output.find(&format!("PASS {slow}")).expect("slow block");
        let fast_block = result.output.find("PASS git --version").expect("fast block");
        assert!(slow_block < fast_block, "{}", result.output);
        assert!(result.output.ends_with("2 passed, 0 failed"), "{}", result.output);
        let data = result.data.expect("data");
        assert_eq!(data["checks"][0]["command"], json!(slow));
        assert_eq!(data["checks"][1]["command"], json!("git --version"));
    }

    /// A command that moves HEAD in one lane fails the run at once: the other
    /// lane's long command is stopped (it never passes, and the call returns
    /// long before it could have ended), and the checkout is put back. Whether
    /// the stopped command reports a failed finish or none is left open: on a
    /// loaded machine its shell may fail on its own before the drop.
    #[tokio::test]
    async fn a_head_move_in_one_lane_stops_the_run() {
        let dir = tempfile::tempdir().expect("temp dir");
        git_repo(dir.path());
        let before = head_state(dir.path()).await.expect("head before");
        let long_for = Duration::from_secs(60);
        let long = crate::tool::agent::shell::test_sleep(long_for);
        let finished: Arc<std::sync::Mutex<Vec<(usize, bool)>>> = Arc::default();
        let sink = finished.clone();
        let tool = tool_in(dir.path())
            .with_check_commands(vec!["git switch -q -c moved".to_string(), long])
            .with_lanes(lanes(&["mover", "main"]))
            .with_head_guard()
            .with_progress(Arc::new(move |step| {
                if let CheckProgress::CommandFinished { index, passed, .. } = step {
                    sink.lock().expect("finished").push((index, passed));
                }
            }));

        let started = Instant::now();
        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        assert!(!result.success, "{}", result.output);
        assert!(result.output.contains("changed the checkout's HEAD"), "{}", result.output);
        let finished = finished.lock().expect("finished").clone();
        assert!(!finished.contains(&(1, true)), "the long command passed: {finished:?}");
        let elapsed = started.elapsed();
        // Had the long command run to its end, the call could not return
        // before it: anything shorter means it was cut, however slow the
        // machine made the rest of the run.
        assert!(elapsed < long_for, "the other lane kept running: {elapsed:?}");
        assert_eq!(head_state(dir.path()).await.expect("head after"), before);
    }

    /// A commit landing on the checked branch during a guarded run (plan
    /// be229950, on real git): the run fails with the forward-move error and
    /// the branch keeps the new commit.
    #[tokio::test]
    async fn a_forward_move_of_the_branch_is_not_rewound() {
        let dir = tempfile::tempdir().expect("temp dir");
        git_repo(dir.path());
        let before = head_state(dir.path()).await.expect("head before");
        let tool = tool_in(dir.path())
            .with_check_commands(vec![
                "git -c user.name=test -c user.email=test@example.com commit --quiet --allow-empty -m landed"
                    .to_string(),
            ])
            .with_head_guard();

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        let after = head_state(dir.path()).await.expect("head after");
        assert_eq!(after.branch, before.branch);
        assert_ne!(after.commit, before.commit, "the commit is kept");
        assert!(!result.success, "{}", result.output);
        let branch = before.branch.as_deref().expect("on a branch");
        assert!(
            result.output.contains(&format!(
                "the branch {branch} moved forward from {} to {} during the run",
                &before.commit[..8],
                &after.commit[..8]
            )),
            "{}",
            result.output
        );
    }

    /// The probe brackets the whole lane phase: a tree change in one lane
    /// marks every passing command, with the same two hashes.
    #[tokio::test]
    async fn a_tree_change_in_a_lane_run_marks_every_passing_command() {
        let dir = tempfile::tempdir().expect("temp dir");
        git_repo(dir.path());
        let tool = tool_in(dir.path())
            .with_check_commands(vec![
                "git config --file tracked.txt test.value changed".to_string(),
                "git --version".to_string(),
            ])
            .with_lanes(lanes(&["writer", "main"]));

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        assert!(result.output.contains("2 passed, 0 failed"), "{}", result.output);
        assert_eq!(
            result.output.matches("changed files; not recorded").count(),
            2,
            "{}",
            result.output
        );
        let data = result.data.expect("data");
        let checks = data["checks"].as_array().expect("checks");
        assert_ne!(checks[0]["tree_before"], checks[0]["tree_after"], "{data}");
        assert_eq!(checks[0]["tree_before"], checks[1]["tree_before"], "{data}");
        assert_eq!(checks[0]["tree_after"], checks[1]["tree_after"], "{data}");
    }

    /// A single lane keeps today's per-command slots (the wait is heard on
    /// the command); two lanes wait once for the whole phase.
    #[tokio::test]
    async fn one_lane_keeps_per_command_slots() {
        let dir = tempfile::tempdir().expect("temp dir");
        let slots_dir = dir.path().join("slots");
        let machine = Arc::new(RwLock::new(MachineConfig { heavy_commands: 1 }));
        for (lane_names, waits_on) in [(["x", "x"], Some(0)), (["x", "y"], None)] {
            let held = HeavySlots::new(slots_dir.clone(), 1)
                .try_take()
                .guard()
                .expect("the test holds the only slot");
            // The slot frees as soon as the run says it waits for it.
            let held = std::sync::Mutex::new(Some(held));
            let (heard, record) = output_recorder();
            let progress: CheckProgressFn = Arc::new(move |step| {
                if let CheckProgress::Output { text, .. } = step {
                    if text.contains("waiting for a build slot") {
                        held.lock().expect("held").take();
                    }
                }
                record(step);
            });
            let tool = tool_in(dir.path())
                .with_check_commands(commands(&["git --version", "git --version --build-options"]))
                .with_lanes(lanes(&lane_names))
                .with_machine(machine.clone(), slots_dir.clone())
                .with_progress(progress);

            let result = tool.execute(json!({ "purpose": "run the checks" })).await;

            assert!(result.output.contains("2 passed, 0 failed"), "{}", result.output);
            for index in [None, Some(0), Some(1)] {
                let waited = printed(&heard, index).contains("waiting for a build slot");
                assert_eq!(waited, index == waits_on, "{lane_names:?} at {index:?}");
            }
        }
    }

    /// A check that hits the silence limit is one failing block that names the
    /// reason, with no exit code. A passing check after a failing one is
    /// covered by `a_core_git_op_check_is_refused`, which uses the shell's own
    /// five-minute silence limit and so is not load-sensitive.
    #[tokio::test]
    async fn a_silent_check_fails_with_the_silence_timeout() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tool = tool_in(dir.path())
            .with_check_commands(vec![crate::tool::agent::shell::test_sleep(
                Duration::from_secs(30),
            )])
            .with_limits(Some(Duration::from_secs(1)), Duration::from_secs(60));

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("FAIL ") && result.output.contains("silence timeout"),
            "the silence timeout is not named: {}",
            result.output
        );
        assert!(
            result.output.contains("0 passed, 1 failed"),
            "{}",
            result.output
        );
        let data = result.data.expect("data");
        assert!(
            data["checks"][0]["exit_code"].is_null(),
            "a killed check never exits: {data}"
        );
    }

    /// Regression (plan b142f825): a workspace run's own passing tests print
    /// about 483 KiB of `test ... ok` lines, so the 256 KiB full-output tail
    /// held passing lines only, the entry said it was truncated, and Mnemo's
    /// flake rerun never ran. The tail is taken without those lines now, so a
    /// long passing suite keeps the failure.
    #[tokio::test]
    async fn a_long_passing_suite_keeps_the_failure_in_the_full_output() {
        let dir = tempfile::tempdir().expect("temp dir");
        // Shaped like `cargo test --workspace --no-fail-fast`: one binary with
        // a 10 s budget overrun, then a second binary whose passing lines alone
        // outgrow the cap, then cargo's own failure block.
        let mut suite = String::new();
        suite.push_str("     Running unittests src/lib.rs (target/debug/deps/mnemo-abc123)\n");
        suite.push_str("running 4501 tests\n");
        for index in 0..4500 {
            suite.push_str(&format!("test tool::agent::passing_{index:05} ... ok\n"));
        }
        suite.push_str("test tool::agent::a_slow_test ... FAILED\n");
        suite.push_str("\nfailures:\n\n---- tool::agent::a_slow_test stdout ----\n");
        suite.push_str("a_slow_test exceeded the 10 s test budget\n\n");
        suite.push_str("failures:\n    tool::agent::a_slow_test\n\n");
        suite.push_str(
            "test result: FAILED. 4500 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; \
             finished in 34.56s\n",
        );
        suite.push_str("\n     Running unittests src/main.rs (target/debug/deps/mnemo_app-def456)\n");
        suite.push_str("running 6000 tests\n");
        for index in 0..6000 {
            suite.push_str(&format!("test mnemo2::team::check_run::case_{index:05} ... ok\n"));
        }
        suite.push_str(
            "\ntest result: ok. 6000 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; \
             finished in 12.34s\n",
        );
        suite.push_str("\nerror: 1 target failed:\n    `cargo test --workspace --no-fail-fast`\n");
        assert!(
            suite.len() > FULL_OUTPUT_TAIL_BYTES,
            "the fixture must outgrow the cap: {} bytes",
            suite.len()
        );
        std::fs::write(dir.path().join("suite.log"), &suite).expect("fixture");
        let mut tool = tool_in(dir.path()).with_full_output();
        // `validated_check_command` refuses the `;` the fixture command needs to
        // exit 1 after printing, so the command goes in directly.
        tool.check_commands = vec![crate::tool::agent::shell::test_print_file_and_fail("suite.log")];

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        assert!(result.success, "{}", result.output);
        let data = result.data.expect("data");
        let entry = &data["checks"][0];
        assert!(
            entry["output_truncated"] == json!(false),
            "the failure is missing from the full output: it was cut"
        );
        let tail = entry["output_tail"].as_str().expect("output_tail");
        assert!(
            tail.contains("test tool::agent::a_slow_test ... FAILED"),
            "the FAILED line is missing from the full output"
        );
        assert!(
            tail.contains("a_slow_test exceeded the 10 s test budget"),
            "the overrun panic is missing from the full output"
        );
        assert!(
            tail.contains("test result: FAILED. 4500 passed; 1 failed"),
            "the failing binary's test result line is missing"
        );
        assert!(
            tail.contains("test result: ok. 6000 passed; 0 failed"),
            "the passing binary's test result line is missing"
        );
        assert!(
            tail.lines().all(|line| !line.trim().ends_with(" ... ok")),
            "a passing test line survived in the full output"
        );
    }

    /// The lines [`without_passing_test_lines`] drops and the ones it keeps
    /// (plan b142f825): a passing or ignored test line carries nothing the
    /// flake rerun reads, and every failure line it does read stays.
    #[test]
    fn passing_and_ignored_test_lines_are_dropped_and_the_rest_kept() {
        let text = "     Running unittests src/lib.rs (target/debug/deps/mnemo-abc)\n\
                    running 3 tests\n\
                    test a::passing ... ok\n\
                    test src/lib.rs - a::doctest (line 3) ... ok\n\
                    test a::skipped ... ignored\n\
                    test a::skipped_too ... ignored, timing race under load\n\
                    test a::broken ... FAILED\n\
                    \n\
                    ---- a::broken stdout ----\n\
                    a::broken exceeded the 10 s test budget\n\
                    \n\
                    failures:\n\
                    \x20   a::broken\n\
                    \n\
                    test result: FAILED. 1 passed; 1 failed; 2 ignored\n";

        let kept = without_passing_test_lines(text);

        assert_eq!(
            kept,
            "     Running unittests src/lib.rs (target/debug/deps/mnemo-abc)\n\
             running 3 tests\n\
             test a::broken ... FAILED\n\
             \n\
             ---- a::broken stdout ----\n\
             a::broken exceeded the 10 s test budget\n\
             \n\
             failures:\n\
             \x20   a::broken\n\
             \n\
             test result: FAILED. 1 passed; 1 failed; 2 ignored\n",
            "{kept}"
        );
    }

    /// A heal host that records what it was asked and answers like a healthy
    /// machine: `cargo metadata` lists one package, `cargo clean` succeeds, no
    /// sccache runs. Nothing here runs cargo, scans processes or sleeps.
    #[derive(Default)]
    struct RecordingHealHost {
        /// Every cargo helper call: its arguments, then its environment.
        calls: std::sync::Mutex<Vec<HelperCall>>,
    }

    /// One helper call: its arguments, then its environment.
    type HelperCall = (String, Vec<(String, PathBuf)>);

    impl RecordingHealHost {
        /// The helper calls' arguments, in order.
        fn arguments(&self) -> Vec<String> {
            self.calls
                .lock()
                .expect("calls")
                .iter()
                .map(|(args, _)| args.clone())
                .collect()
        }
    }

    #[async_trait]
    impl HealHost for RecordingHealHost {
        async fn run_cargo(
            &self,
            args: &[String],
            _cwd: &Path,
            env: &[(&'static str, PathBuf)],
        ) -> Result<crate::tool::agent::cache_heal::HelperOutput, String> {
            self.calls.lock().expect("calls").push((
                args.join(" "),
                env.iter()
                    .map(|(key, value)| (key.to_string(), value.clone()))
                    .collect(),
            ));
            let stdout = if args.first().map(String::as_str) == Some("metadata") {
                json!({ "packages": [{ "name": "healme" }] }).to_string()
            } else {
                String::new()
            };
            Ok(crate::tool::agent::cache_heal::HelperOutput {
                success: true,
                stdout,
                stderr: String::new(),
            })
        }

        fn processes(&self) -> Vec<crate::process_tree::ProcessInfo> {
            Vec::new()
        }

        fn now(&self) -> std::time::SystemTime {
            std::time::SystemTime::UNIX_EPOCH
        }

        fn rustc_wrapper(&self, _cwd: &Path) -> Option<String> {
            None
        }

        async fn restart_sccache(&self) -> Result<(), String> {
            Err("a healthy machine never restarts sccache".to_string())
        }
    }

    /// A temp cargo crate (`healme`, its own workspace) with one test whose body
    /// is `body`, where `@MARKER@` stands for the incremental-session marker.
    fn heal_crate(root: &Path, body: &str) {
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"healme\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
        )
        .expect("manifest");
        std::fs::create_dir_all(root.join("src")).expect("src dir");
        let body = body.replace(
            "@MARKER@",
            crate::tool::agent::cache_heal::INCREMENTAL_MARKER,
        );
        std::fs::write(
            root.join("src/lib.rs"),
            format!("#[test]\nfn links() {{\n{body}\n}}\n"),
        )
        .expect("library");
    }

    /// Prints both halves of the broken-cache signature and panics on its first
    /// run only (it makes `counter.txt`); it passes from then on.
    const BROKEN_ONCE: &str = r#"
    let counter = std::path::Path::new("counter.txt");
    if !counter.exists() {
        std::fs::write(counter, "1").unwrap();
        println!("note: @MARKER@ `x-working`: Access is denied. (os error 5)");
        println!("rust-lld: error: undefined symbol: anon.1");
        panic!("first run");
    }
"#;

    /// Prints the signature and panics on EVERY run, and counts its runs in
    /// `runs.txt`.
    const BROKEN_ALWAYS: &str = r#"
    use std::io::Write;
    let mut runs = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("runs.txt")
        .unwrap();
    writeln!(runs, "run").unwrap();
    println!("note: @MARKER@ `x-working`: Access is denied. (os error 5)");
    println!("rust-lld: error: undefined symbol: anon.1");
    panic!("still broken");
"#;

    /// A cargo check that fails with both markers is cleaned for every
    /// workspace package, in its own lane's target folder, and run once more;
    /// the retry's result is the check's, and the headline and the entry say so
    /// (plan ebcbdbef).
    #[tokio::test]
    async fn a_broken_incremental_cache_is_healed_and_the_command_retried_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        heal_crate(dir.path(), BROKEN_ONCE);
        let host = Arc::new(RecordingHealHost::default());
        let (heard, progress) = output_recorder();
        let tool = tool_in(dir.path())
            .with_check_commands(vec!["cargo test".to_string()])
            .with_lanes(lanes(&["heal"]))
            .with_heal_host(host.clone())
            .with_progress(progress);

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        let note = "healed a broken incremental cache (cleaned 1 crate) and retried";
        assert!(result.output.contains("1 passed, 0 failed"), "{}", result.output);
        assert!(
            result.output.contains("PASS cargo test (exit 0, "),
            "{}",
            result.output
        );
        assert!(
            result.output.contains(&format!("; {note})")),
            "the headline keeps the note whole: {}",
            result.output
        );
        let data = result.data.expect("data");
        let entry = &data["checks"][0];
        assert_eq!(entry["healed"], json!(note), "{entry}");
        assert_eq!(entry["exit_code"], json!(0), "{entry}");
        assert_eq!(
            host.arguments(),
            vec![
                "metadata --no-deps --format-version 1".to_string(),
                "clean -p healme".to_string(),
            ],
            "metadata, then one clean for the package it listed"
        );
        let lane_dir = lane_target_dir(&checkout(&dir), "heal");
        for (args, env) in host.calls.lock().expect("calls").iter() {
            assert_eq!(
                env,
                &vec![("CARGO_TARGET_DIR".to_string(), lane_dir.clone())],
                "{args} runs in the command's own target folder"
            );
        }
        let said = printed(&heard, Some(0));
        assert!(
            said.contains("Mnemo found a broken incremental build cache"),
            "the live view says why the command runs again: {said}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("counter.txt")).expect("counter"),
            "1"
        );
    }

    /// The heal is exactly one retry: a retry that fails the same way is a
    /// failure that names the cleaned crates and says sccache was not restarted,
    /// and the command ran twice, not three times.
    #[tokio::test]
    async fn a_heal_that_does_not_help_fails_after_exactly_one_retry() {
        let dir = tempfile::tempdir().expect("temp dir");
        heal_crate(dir.path(), BROKEN_ALWAYS);
        let host = Arc::new(RecordingHealHost::default());
        let tool = tool_in(dir.path())
            .with_check_commands(vec!["cargo test".to_string()])
            .with_lanes(lanes(&["heal"]))
            .with_heal_host(host.clone());

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        assert!(result.output.contains("0 passed, 1 failed"), "{}", result.output);
        assert!(
            result.output.contains(
                "(cleaned 1 crate: healme; sccache not restarted) and retried, but the heal did not help)"
            ),
            "{}",
            result.output
        );
        assert_eq!(host.arguments().len(), 2, "{:?}", host.arguments());
        let runs = std::fs::read_to_string(dir.path().join("runs.txt")).expect("runs");
        assert_eq!(runs.lines().count(), 2, "the command ran once, then once more");
    }

    /// `with_cache_heal(false)` leaves the failure as it was: nothing is
    /// cleaned and the command is not run again.
    #[tokio::test]
    async fn a_switched_off_heal_leaves_the_failure() {
        let dir = tempfile::tempdir().expect("temp dir");
        heal_crate(dir.path(), BROKEN_ONCE);
        let host = Arc::new(RecordingHealHost::default());
        let tool = tool_in(dir.path())
            .with_check_commands(vec!["cargo test".to_string()])
            .with_lanes(lanes(&["heal"]))
            .with_cache_heal(false)
            .with_heal_host(host.clone());

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        assert!(result.output.contains("0 passed, 1 failed"), "{}", result.output);
        assert!(!result.output.contains("healed"), "{}", result.output);
        assert!(host.arguments().is_empty(), "{:?}", host.arguments());
        let data = result.data.expect("data");
        assert!(data["checks"][0].get("healed").is_none(), "{data}");
        assert_eq!(data["checks"][0]["tests"]["failed"], json!(1), "the test panicked: {data}");
    }

    /// Without `with_cache_heal` the setting is read from the checkout's own
    /// `.coding/checks.toml`: `[heal] incremental_cache = false` switches the
    /// heal off for a worker session's `run_checks` as for Mnemo's runs.
    #[tokio::test]
    async fn the_checkouts_heal_setting_switches_the_heal_off() {
        let dir = tempfile::tempdir().expect("temp dir");
        heal_crate(dir.path(), BROKEN_ONCE);
        std::fs::create_dir_all(dir.path().join(".coding")).expect("coding dir");
        std::fs::write(
            dir.path().join(".coding").join("checks.toml"),
            "[heal]\nincremental_cache = false\n",
        )
        .expect("checks.toml");
        let host = Arc::new(RecordingHealHost::default());
        let tool = tool_in(dir.path())
            .with_check_commands(vec!["cargo test".to_string()])
            .with_lanes(lanes(&["heal"]))
            .with_heal_host(host.clone());

        let result = tool.execute(json!({ "purpose": "run the checks" })).await;

        assert!(result.output.contains("0 passed, 1 failed"), "{}", result.output);
        assert!(host.arguments().is_empty(), "{:?}", host.arguments());
        let data = result.data.expect("data");
        assert_eq!(data["checks"][0]["tests"]["failed"], json!(1), "the test panicked: {data}");
    }
}
