// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Healing a broken Rust incremental build cache (plan ebcbdbef).
//!
//! On Windows a cargo build can leave one of the checkout's own crates with a
//! library that no longer links: `rustc` prints `did not finalize incremental
//! compilation session directory …-working: Access is denied. (os error 5)`,
//! and the next link fails with `undefined symbol: anon.<hash>` or `linking
//! with `rust-lld.exe` failed`. The broken libraries sit in
//! `target/<profile>/deps`, so deleting `incremental` does not help —
//! `cargo clean -p` for every workspace crate does — and a shared `sccache`
//! server whose `rustc` children hung for hours holding file handles is a seen
//! cause of it.
//!
//! [`run_with_heal`] is the whole rule: a cargo command that failed with BOTH
//! markers is cleaned (in the command's own target folder, using the crate list
//! `cargo metadata` reports) and run exactly once more, and the retry's result
//! is the check's result. A compile error, a test failure, a lint finding, a
//! timeout or a non-cargo command never heals, and a heal that itself fails
//! never retries.
//!
//! Everything runs through [`HealHost`], so the tests drive a fake process
//! runner and a fixed clock: they never run cargo, scan the machine or sleep.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;

use crate::process_tree::{list_processes, ProcessInfo};

/// The `rustc` message that marks an incremental compilation session the
/// compiler could not finalize — one half of the broken-cache signature.
pub const INCREMENTAL_MARKER: &str =
    "did not finalize incremental compilation session directory";

/// How long a `rustc` child of the shared `sccache` server must have run before
/// the server counts as stuck.
///
/// A working `rustc` finishes a crate in seconds; a server whose children hold
/// file handles for half an hour is the wedged state that leaves an incremental
/// cache broken. Anything younger is a build in flight, and stopping its server
/// would fail it.
pub const STUCK_RUSTC_AGE: Duration = Duration::from_secs(30 * 60);

/// How long one `cargo` helper (`metadata`, `clean`) may run before the heal
/// gives up on it.
const HELPER_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The number of trailing `stderr` lines an error message keeps.
const ERROR_TAIL_LINES: usize = 20;

/// Whether `command` runs `cargo`.
///
/// The first word after any leading `NAME=value` environment assignments is the
/// program: `cargo`, or a path (or an `cargo.exe`) whose file stem is `cargo`.
/// Only such a command can produce the incremental-session marker, so anything
/// else is left alone without even looking at its output.
pub fn is_cargo_command(command: &str) -> bool {
    command
        .split_whitespace()
        .find(|word| !is_env_assignment(word))
        .is_some_and(|program| {
            let program = unquote(program);
            Path::new(&program)
                .file_stem()
                .is_some_and(|stem| stem.eq_ignore_ascii_case("cargo"))
        })
}

/// Whether `word` is a leading `NAME=value` environment assignment rather than
/// the program.
fn is_env_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_')
    })
}

/// Whether a failed command's output carries the broken-cache signature: the
/// incremental-session marker AND a link failure.
///
/// `exit_code` must be a real non-zero exit — `None` means the command timed out
/// or never started, which is never a broken cache. Both markers are required,
/// because a plain link error is a real failure and cleaning would only hide it.
pub fn broken_incremental_cache(exit_code: Option<i32>, output: &str) -> bool {
    if !exit_code.is_some_and(|code| code != 0) {
        return false;
    }
    if !output.contains(INCREMENTAL_MARKER) {
        return false;
    }
    output.contains("undefined symbol")
        || output
            .lines()
            .any(|line| line.contains("linking with `") && line.contains("` failed"))
}

/// The crate names `cargo metadata --no-deps --format-version 1` lists, in
/// order and without duplicates.
///
/// Errors on unreadable JSON and on a workspace with no packages, so the heal
/// never runs `cargo clean` with an empty crate list (which would clean the
/// whole target folder — including the dependencies every other lane just
/// built).
pub fn workspace_packages(metadata_json: &str) -> Result<Vec<String>, String> {
    let value: serde_json::Value = serde_json::from_str(metadata_json)
        .map_err(|error| format!("could not read cargo metadata: {error}"))?;
    let mut packages: Vec<String> = Vec::new();
    let entries = value
        .get("packages")
        .and_then(|packages| packages.as_array())
        .ok_or_else(|| "cargo metadata listed no packages".to_string())?;
    for entry in entries {
        let Some(name) = entry.get("name").and_then(|name| name.as_str()) else {
            continue;
        };
        if !packages.iter().any(|known| known == name) {
            packages.push(name.to_string());
        }
    }
    if packages.is_empty() {
        return Err("cargo metadata listed no packages".to_string());
    }
    Ok(packages)
}

/// The arguments of the `cargo metadata` run that lists the workspace's own
/// crates: the command's `--manifest-path` is carried over, so the metadata
/// describes the same workspace the failed command built.
pub fn metadata_args(command: &str) -> Vec<String> {
    let mut args = arguments(&["metadata", "--no-deps", "--format-version", "1"]);
    copy_manifest_path(&mut args, command);
    args
}

/// The arguments of the `cargo clean` run: one `-p` per workspace crate plus
/// the failed command's own `--manifest-path`, `--target-dir`, `--release` and
/// `--profile`.
///
/// The target folder is the one the failed command used, so the clean never
/// touches another lane's or another checkout's artifacts.
pub fn clean_args(packages: &[String], command: &str) -> Vec<String> {
    let mut args = arguments(&["clean"]);
    for package in packages {
        args.push("-p".to_string());
        args.push(package.clone());
    }
    copy_manifest_path(&mut args, command);
    if let Some(target_dir) = flag_value(command, "--target-dir") {
        args.push("--target-dir".to_string());
        args.push(target_dir);
    }
    if has_flag(command, "--release") {
        args.push("--release".to_string());
    }
    if let Some(profile) = flag_value(command, "--profile") {
        args.push("--profile".to_string());
        args.push(profile);
    }
    args
}

/// Whether a `RUSTC_WRAPPER` value names `sccache` — the only wrapper whose
/// server Mnemo knows how to restart.
pub fn names_sccache(wrapper: &str) -> bool {
    let wrapper = unquote(wrapper.trim());
    Path::new(&wrapper)
        .file_stem()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("sccache"))
}

/// Whether the shared `sccache` server has a `rustc` child that has run for
/// longer than [`STUCK_RUSTC_AGE`].
///
/// Only such a server is stopped: one server serves every project, worktree and
/// parallel check run on the machine, so a healthy one must keep running. A
/// process whose start time is unknown never counts as stuck.
pub fn stuck_sccache(processes: &[ProcessInfo], now: SystemTime) -> bool {
    processes.iter().any(|process| {
        names_process(&process.name, "rustc")
            && processes.iter().any(|parent| {
                parent.pid == process.parent_pid && names_process(&parent.name, "sccache")
            })
            && process
                .started
                .is_some_and(|started| now.duration_since(started).is_ok_and(|age| age > STUCK_RUSTC_AGE))
    })
}

/// The output of one helper command: whether it exited zero, and what it said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperOutput {
    /// Whether the command exited with status zero.
    pub success: bool,
    /// Everything the command printed on stdout.
    pub stdout: String,
    /// Everything the command printed on stderr.
    pub stderr: String,
}

/// Everything the heal needs from the machine, so the rule itself stays pure.
///
/// The real implementation is [`SystemHealHost`]; the tests implement this with
/// fixtures and a fixed clock and so never run cargo, scan processes or sleep.
#[async_trait]
pub trait HealHost: Send + Sync {
    /// Run `cargo` with `args` in `cwd`, with `env` added to its environment.
    async fn run_cargo(
        &self,
        args: &[String],
        cwd: &Path,
        env: &[(&'static str, PathBuf)],
    ) -> Result<HelperOutput, String>;

    /// Every process on the machine, as one snapshot.
    fn processes(&self) -> Vec<ProcessInfo>;

    /// The current time, so the stuck-server check is testable.
    fn now(&self) -> SystemTime;

    /// The `rustc` wrapper the command runs under, when one can be named.
    fn rustc_wrapper(&self, cwd: &Path) -> Option<String>;

    /// Stop the shared `sccache` server through `sccache` itself and start a
    /// fresh detached one.
    async fn restart_sccache(&self) -> Result<(), String>;
}

/// The real host: real cargo, the real process list, the real clock and the
/// real `sccache` server.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemHealHost;

#[async_trait]
impl HealHost for SystemHealHost {
    async fn run_cargo(
        &self,
        args: &[String],
        cwd: &Path,
        env: &[(&'static str, PathBuf)],
    ) -> Result<HelperOutput, String> {
        let mut command = tokio::process::Command::new("cargo");
        command
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // A helper past HELPER_TIMEOUT is dropped; without this it would
            // keep running and hold the target folder's build lock.
            .kill_on_drop(true);
        for (key, value) in env {
            command.env(key, value);
        }
        match tokio::time::timeout(HELPER_TIMEOUT, command.output()).await {
            Ok(Ok(output)) => Ok(HelperOutput {
                success: output.status.success(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            }),
            Ok(Err(error)) => Err(format!("could not run cargo: {error}")),
            Err(_) => Err(format!(
                "cargo did not finish within {} s",
                HELPER_TIMEOUT.as_secs()
            )),
        }
    }

    fn processes(&self) -> Vec<ProcessInfo> {
        list_processes()
    }

    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn rustc_wrapper(&self, cwd: &Path) -> Option<String> {
        // A wrapper the command was actually spawned with wins: it is what
        // `cargo` will run.
        if let Some(wrapper) = std::env::var("RUSTC_WRAPPER")
            .ok()
            .filter(|wrapper| !wrapper.trim().is_empty())
        {
            return Some(wrapper);
        }
        // Then the wrapper Mnemo itself hands out (a confirmed `sccache`
        // server), which is added to the command's environment, not ours.
        if let Some(binary) = crate::sccache::current() {
            return Some(binary.to_string_lossy().into_owned());
        }
        configured_wrapper(cwd)
    }

    async fn restart_sccache(&self) -> Result<(), String> {
        tokio::task::spawn_blocking(crate::sccache::restart_server)
            .await
            .map_err(|error| format!("the sccache restart task failed: {error}"))?
    }
}

/// What one heal did: which crates were cleaned, and whether the shared
/// `sccache` server was restarted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealReport {
    /// The workspace crates `cargo clean -p` was run for.
    pub cleaned: Vec<String>,
    /// Whether a stuck `sccache` server was stopped and a fresh one started.
    pub restarted_sccache: bool,
    /// Why the restart failed, when one was attempted and failed.
    pub restart_error: Option<String>,
}

/// Clean the broken crates of the workspace `command` built, restarting a stuck
/// `sccache` server first when the command builds through `sccache`.
///
/// The order is the point: `cargo metadata` names the crates (never a
/// hard-coded list), a stuck `sccache` server is stopped BEFORE the clean
/// because it holds the broken files, and `cargo clean -p` then runs for every
/// one of them in the command's own target folder. A failed restart does not
/// abort the heal — the clean may still fix the cache — but it is reported.
pub async fn heal(
    host: &dyn HealHost,
    command: &str,
    cwd: &Path,
    env: &[(&'static str, PathBuf)],
) -> Result<HealReport, String> {
    let metadata = host
        .run_cargo(&metadata_args(command), cwd, env)
        .await
        .map_err(|error| format!("cargo metadata failed: {error}"))?;
    if !metadata.success {
        return Err(format!(
            "cargo metadata failed: {}",
            error_tail(&metadata.stderr)
        ));
    }
    let packages = workspace_packages(&metadata.stdout)?;

    let mut restarted_sccache = false;
    let mut restart_error = None;
    let builds_through_sccache = host
        .rustc_wrapper(cwd)
        .is_some_and(|wrapper| names_sccache(&wrapper));
    if builds_through_sccache && stuck_sccache(&host.processes(), host.now()) {
        match host.restart_sccache().await {
            Ok(()) => restarted_sccache = true,
            Err(error) => restart_error = Some(error),
        }
    }

    let cleaned = host
        .run_cargo(&clean_args(&packages, command), cwd, env)
        .await
        .map_err(|error| format!("cargo clean failed: {error}"))?;
    if !cleaned.success {
        return Err(format!(
            "cargo clean failed: {}",
            error_tail(&cleaned.stderr)
        ));
    }
    Ok(HealReport {
        cleaned: packages,
        restarted_sccache,
        restart_error,
    })
}

/// The sentence that rides in the command's headline, saying what the heal did
/// and whether it helped.
///
/// `helped` is whether the retry is no longer a broken-cache failure. When it
/// is not, the note names the cleaned crates and says whether the `sccache`
/// server was restarted, because that is what a reader needs to clean up by
/// hand.
pub fn heal_note(report: &HealReport, helped: bool) -> String {
    let count = report.cleaned.len();
    let noun = if count == 1 { "crate" } else { "crates" };
    let mut inner = format!("cleaned {count} {noun}");
    if helped {
        if report.restarted_sccache {
            inner.push_str(", restarted sccache");
        }
    } else {
        inner.push_str(&format!(": {}", report.cleaned.join(", ")));
        if report.restarted_sccache {
            inner.push_str("; restarted sccache");
        } else {
            inner.push_str("; sccache not restarted");
        }
    }
    if let Some(error) = report.restart_error.as_deref() {
        inner.push_str(&format!("; sccache restart failed: {error}"));
    }
    if helped {
        format!("healed a broken incremental cache ({inner}) and retried")
    } else {
        format!("healed a broken incremental cache ({inner}) and retried, but the heal did not help")
    }
}

/// A finished attempt at a command: what it produced and, when a heal ran, the
/// note that says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealedAttempt<T> {
    /// The attempt's own result — the first one unchanged, or the retry's.
    pub result: T,
    /// What the heal did, when it ran.
    pub note: Option<String>,
}

/// Everything a heal run needs from its caller: the host, whether the heal is
/// switched on, and the command being run with its checkout and environment.
///
/// Bundled into one struct because the crate denies
/// `clippy::too_many_arguments`, which the parameter list would otherwise be
/// eight entries long for.
pub struct HealTarget<'a> {
    /// The machine the heal talks to.
    pub host: &'a dyn HealHost,
    /// Whether the heal is switched on — `load_heal_setting` of the checkout.
    pub enabled: bool,
    /// The command that failed, exactly as the check ran it.
    pub command: &'a str,
    /// The folder the command ran in.
    pub cwd: &'a Path,
    /// The environment the command ran with (its lane's `CARGO_TARGET_DIR`, …).
    pub env: &'a [(&'static str, PathBuf)],
}

/// Run a command, and when it failed with the broken-cache signature, heal the
/// cache and run exactly one more attempt.
///
/// The caller passes the outcome it already has (`first`), a `view` that turns
/// an outcome into `(exit code, combined output)`, and a `retry` that produces
/// a fresh outcome. Nothing is cleaned or retried unless the heal is enabled,
/// the command is cargo, and BOTH markers are present; a heal that fails keeps
/// the first outcome (with a note) and never retries.
pub async fn run_with_heal<T, F, Fut>(
    target: HealTarget<'_>,
    first: T,
    view: impl Fn(&T) -> (Option<i32>, String),
    retry: F,
) -> HealedAttempt<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    let HealTarget {
        host,
        enabled,
        command,
        cwd,
        env,
    } = target;
    if !enabled || !is_cargo_command(command) {
        return HealedAttempt {
            result: first,
            note: None,
        };
    }
    let (exit_code, output) = view(&first);
    if !broken_incremental_cache(exit_code, &output) {
        return HealedAttempt {
            result: first,
            note: None,
        };
    }
    let report = match heal(host, command, cwd, env).await {
        Ok(report) => report,
        Err(error) => {
            return HealedAttempt {
                result: first,
                note: Some(format!(
                    "found a broken incremental cache but could not heal it: {error}"
                )),
            };
        }
    };
    let result = retry().await;
    let (exit_code, output) = view(&result);
    let helped = !broken_incremental_cache(exit_code, &output);
    let note = heal_note(&report, helped);
    HealedAttempt {
        result,
        note: Some(note),
    }
}

/// Whether the heal is enabled for the checkout `checkout`: `[heal]
/// incremental_cache` in its `.coding/checks.toml`.
///
/// Read from the checkout the command runs in, so a worker session's own
/// `run_checks` and Mnemo's runs of the same project agree without extra
/// wiring. The default is on: a missing file, an unreadable file, a missing key
/// and a non-boolean value all mean on, and only a boolean `false` turns the
/// heal off.
pub fn load_heal_setting(checkout: &Path) -> bool {
    let path = checkout.join(".coding").join("checks.toml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return true;
    };
    let Ok(config) = toml::from_str::<toml::Value>(&text) else {
        return true;
    };
    config
        .get("heal")
        .and_then(|heal| heal.get("incremental_cache"))
        .and_then(|flag| flag.as_bool())
        .unwrap_or(true)
}

/// `words` as owned arguments.
fn arguments(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_string()).collect()
}

/// Copy the command's `--manifest-path <p>` (or `--manifest-path=<p>`) onto
/// `args`, so the helper builds the same workspace.
fn copy_manifest_path(args: &mut Vec<String>, command: &str) {
    if let Some(path) = flag_value(command, "--manifest-path") {
        args.push("--manifest-path".to_string());
        args.push(path);
    }
}

/// The value `command` gives `flag`, in either the `--flag <value>` or the
/// `--flag=<value>` spelling.
fn flag_value(command: &str, flag: &str) -> Option<String> {
    let mut words = command.split_whitespace();
    while let Some(word) = words.next() {
        if word == flag {
            return words.next().map(unquote);
        }
        if let Some(value) = word
            .strip_prefix(flag)
            .and_then(|rest| rest.strip_prefix('='))
        {
            return Some(unquote(value));
        }
    }
    None
}

/// Whether `command` carries the bare flag `flag`.
fn has_flag(command: &str, flag: &str) -> bool {
    command.split_whitespace().any(|word| word == flag)
}

/// `value` without the quotes a checks.toml command may carry around it.
fn unquote(value: &str) -> String {
    value
        .trim_matches('"')
        .trim_matches('\'')
        .trim()
        .to_string()
}

/// Whether `name` (a bare name or a path, with or without an `.exe`)
/// identifies the program `expected`, ignoring case.
fn names_process(name: &str, expected: &str) -> bool {
    let name = name.trim();
    Path::new(name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name)
        .eq_ignore_ascii_case(expected)
}

/// The last [`ERROR_TAIL_LINES`] lines of a helper's stderr, for an error
/// message.
fn error_tail(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().collect();
    let start = lines.len().saturating_sub(ERROR_TAIL_LINES);
    let tail = lines[start..].join("\n");
    if tail.trim().is_empty() {
        "no error output".to_string()
    } else {
        tail
    }
}

/// The `build.rustc-wrapper` a cargo config file declares, or `None`.
fn config_wrapper(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let config: toml::Value = toml::from_str(&text).ok()?;
    let wrapper = config.get("build")?.get("rustc-wrapper")?.as_str()?;
    let wrapper = unquote(wrapper);
    (!wrapper.is_empty()).then_some(wrapper)
}

/// The `build.rustc-wrapper` the checkout's cargo configuration declares: the
/// nearest `.cargo/config.toml` (or `.cargo/config`) from `cwd` upwards, then
/// `$CARGO_HOME` (or `~/.cargo`).
fn configured_wrapper(cwd: &Path) -> Option<String> {
    for directory in cwd.ancestors() {
        let cargo = directory.join(".cargo");
        for name in ["config.toml", "config"] {
            if let Some(wrapper) = config_wrapper(&cargo.join(name)) {
                return Some(wrapper);
            }
        }
    }
    let home = std::env::var_os("CARGO_HOME").map(PathBuf::from).or_else(|| {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(|home| PathBuf::from(home).join(".cargo"))
    });
    home.and_then(|cargo| config_wrapper(&cargo.join("config.toml")))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;

    use super::*;

    /// The fixed clock every test reads: the stuck-child ages are measured
    /// against it, so nothing sleeps.
    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    /// One command attempt, as the caller hands it to [`run_with_heal`].
    #[derive(Debug, Clone)]
    struct Attempt {
        exit: Option<i32>,
        output: String,
    }

    /// The `view` every test uses: an attempt's exit code and its output.
    fn view(attempt: &Attempt) -> (Option<i32>, String) {
        (attempt.exit, attempt.output.clone())
    }

    /// A heal target for `command`: the fake host, this test's clock-driven
    /// checkout and an empty environment.
    fn target<'a>(host: &'a FakeHost, enabled: bool, command: &'a str) -> HealTarget<'a> {
        HealTarget {
            host,
            enabled,
            command,
            cwd: Path::new("."),
            env: &[],
        }
    }

    /// A failed attempt.
    fn failed(exit: i32, output: &str) -> Attempt {
        Attempt {
            exit: Some(exit),
            output: output.to_string(),
        }
    }

    /// A passing attempt.
    fn passed() -> Attempt {
        Attempt {
            exit: Some(0),
            output: "test result: ok. 3 passed; 0 failed".to_string(),
        }
    }

    /// The broken-cache signature: rustc failed to finalize an incremental
    /// session and the link that followed failed with an undefined symbol.
    fn broken_output() -> String {
        "error: rustc did not finalize incremental compilation session directory \
         `target/debug/incremental/alpha-1a2b-working`: Access is denied. (os error 5)\n\
         error: linking with `rust-lld.exe` failed: exit code: 1\n\
         undefined symbol: anon.6f3c2b1a"
            .to_string()
    }

    /// A host that records every call in order and answers from fixtures: no
    /// cargo runs, no process is scanned and the clock never moves.
    struct FakeHost {
        calls: Mutex<Vec<String>>,
        packages: Vec<String>,
        wrapper: Option<String>,
        processes: Vec<ProcessInfo>,
        restart: Result<(), String>,
        metadata_ok: bool,
        clean_ok: bool,
    }

    impl FakeHost {
        fn new() -> Self {
            FakeHost {
                calls: Mutex::new(Vec::new()),
                packages: vec!["alpha".to_string(), "beta".to_string()],
                // Forward slashes: macOS reads no folder in a path with backslashes.
                wrapper: Some("C:/tools/sccache.exe".to_string()),
                processes: Vec::new(),
                restart: Ok(()),
                metadata_ok: true,
                clean_ok: true,
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("calls").clone()
        }

        fn record(&self, call: impl Into<String>) {
            self.calls.lock().expect("calls").push(call.into());
        }
    }

    #[async_trait]
    impl HealHost for FakeHost {
        async fn run_cargo(
            &self,
            args: &[String],
            _cwd: &Path,
            _env: &[(&'static str, PathBuf)],
        ) -> Result<HelperOutput, String> {
            self.record(args.join(" "));
            if args.first().is_some_and(|arg| arg == "metadata") {
                let packages = self
                    .packages
                    .iter()
                    .map(|name| format!("{{\"name\":\"{name}\"}}"))
                    .collect::<Vec<_>>()
                    .join(",");
                return Ok(HelperOutput {
                    success: self.metadata_ok,
                    stdout: if self.metadata_ok {
                        format!("{{\"packages\":[{packages}]}}")
                    } else {
                        String::new()
                    },
                    stderr: if self.metadata_ok {
                        String::new()
                    } else {
                        "error: could not read cargo metadata".to_string()
                    },
                });
            }
            Ok(HelperOutput {
                success: self.clean_ok,
                stdout: String::new(),
                stderr: if self.clean_ok {
                    String::new()
                } else {
                    "error: failed to remove file".to_string()
                },
            })
        }

        fn processes(&self) -> Vec<ProcessInfo> {
            self.processes.clone()
        }

        fn now(&self) -> SystemTime {
            now()
        }

        fn rustc_wrapper(&self, _cwd: &Path) -> Option<String> {
            self.wrapper.clone()
        }

        async fn restart_sccache(&self) -> Result<(), String> {
            self.record("restart sccache");
            self.restart.clone()
        }
    }

    /// An sccache server (pid 10) with one `rustc` child (pid 11) that has run
    /// for `age`.
    fn sccache_tree(age: Duration) -> Vec<ProcessInfo> {
        vec![
            ProcessInfo {
                pid: 10,
                parent_pid: 1,
                name: "sccache.exe".to_string(),
                started: Some(now()),
            },
            ProcessInfo {
                pid: 11,
                parent_pid: 10,
                name: "rustc.exe".to_string(),
                started: Some(now() - age),
            },
        ]
    }

    /// The broken cache is cleaned and the command runs exactly once more; the
    /// retry's result is the check's result and the note says what was healed.
    #[tokio::test]
    async fn heals_and_retries_once_when_both_markers_are_present() {
        let host = FakeHost::new();
        let retries = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&retries);
        let attempt = run_with_heal(
            target(&host, true, "cargo test --workspace"),
            failed(101, &broken_output()),
            view,
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async { passed() }
            },
        )
        .await;

        assert_eq!(
            host.calls(),
            vec![
                "metadata --no-deps --format-version 1".to_string(),
                "clean -p alpha -p beta".to_string(),
            ],
            "the crates come from cargo metadata, in the command's own target folder"
        );
        assert_eq!(
            retries.load(Ordering::SeqCst),
            1,
            "the command runs exactly once more"
        );
        assert_eq!(
            attempt.result.exit,
            Some(0),
            "the retry's result is the check's result"
        );
        assert_eq!(
            attempt.note.as_deref(),
            Some("healed a broken incremental cache (cleaned 2 crates) and retried")
        );
    }

    /// A plain link error is a real failure: nothing is cleaned and nothing is
    /// retried.
    #[tokio::test]
    async fn does_not_heal_a_plain_link_error_without_the_incremental_marker() {
        let host = FakeHost::new();
        let retries = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&retries);
        let link_error = "error: linking with `rust-lld.exe` failed: exit code: 1\n\
                          undefined symbol: anon.6f3c2b1a";
        assert!(!broken_incremental_cache(Some(101), link_error));
        let attempt = run_with_heal(
            target(&host, true, "cargo test"),
            failed(101, link_error),
            view,
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async { passed() }
            },
        )
        .await;

        assert_eq!(attempt.note, None, "no heal note is added");
        assert_eq!(
            attempt.result.exit,
            Some(101),
            "the original failure is reported unchanged"
        );
        assert!(host.calls().is_empty(), "the host is never touched");
        assert_eq!(retries.load(Ordering::SeqCst), 0, "nothing is retried");
    }

    /// Compile errors, test failures, lint findings, timeouts and non-cargo
    /// commands are never healed.
    #[tokio::test]
    async fn does_not_heal_compile_errors_or_test_failures() {
        let cases = [
            (
                "a compile error",
                "cargo test",
                Some(101),
                "error[E0308]: mismatched types\n --> src/lib.rs:1:1".to_string(),
            ),
            (
                "a test failure",
                "cargo test",
                Some(101),
                "test result: FAILED. 3 passed; 1 failed".to_string(),
            ),
            (
                "a lint finding",
                "cargo clippy --workspace",
                Some(1),
                "error: unused variable: `x`".to_string(),
            ),
            ("a timeout", "cargo test", None, broken_output()),
            ("a non-cargo command", "npm test", Some(1), broken_output()),
        ];
        for (label, command, exit, output) in cases {
            let host = FakeHost::new();
            let retries = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&retries);
            let attempt = run_with_heal(
                target(&host, true, command),
                Attempt { exit, output },
                view,
                move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    async { passed() }
                },
            )
            .await;

            assert_eq!(attempt.note, None, "{label} must not be healed");
            assert_eq!(attempt.result.exit, exit, "{label} is reported as before");
            assert!(host.calls().is_empty(), "{label} must not touch the host");
            assert_eq!(
                retries.load(Ordering::SeqCst),
                0,
                "{label} must not be retried"
            );
        }
    }

    /// A retry that fails the same way is the check's result, with one retry
    /// only and a note that names the crates and the sccache state.
    #[tokio::test]
    async fn reports_failure_after_one_unsuccessful_retry() {
        let host = FakeHost::new();
        let retries = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&retries);
        let attempt = run_with_heal(
            target(&host, true, "cargo test"),
            failed(101, &broken_output()),
            view,
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async { failed(101, &broken_output()) }
            },
        )
        .await;

        assert_eq!(
            retries.load(Ordering::SeqCst),
            1,
            "there is never a second retry"
        );
        assert_eq!(
            attempt.result.exit,
            Some(101),
            "the retry's failure is the check's result"
        );
        let note = attempt.note.expect("a heal note is added");
        assert!(note.contains("the heal did not help"), "{note}");
        assert!(note.contains("alpha, beta"), "the note names the crates: {note}");
        assert!(note.contains("sccache not restarted"), "{note}");
    }

    /// A stuck sccache server is stopped before the clean; a young one and a
    /// non-sccache wrapper leave it running.
    #[tokio::test]
    async fn restarts_sccache_only_when_a_child_rustc_is_older_than_the_threshold() {
        // A rustc child 31 minutes old: the server is stuck, so it goes first.
        let mut host = FakeHost::new();
        host.processes = sccache_tree(Duration::from_secs(31 * 60));
        let attempt = run_with_heal(
            target(&host, true, "cargo test"),
            failed(101, &broken_output()),
            view,
            || async { passed() },
        )
        .await;
        assert_eq!(
            host.calls(),
            vec![
                "metadata --no-deps --format-version 1".to_string(),
                "restart sccache".to_string(),
                "clean -p alpha -p beta".to_string(),
            ],
            "the stop comes before the clean, because the server holds the files"
        );
        assert_eq!(
            attempt.note.as_deref(),
            Some("healed a broken incremental cache (cleaned 2 crates, restarted sccache) and retried")
        );

        // The same tree 29 minutes old: a build in flight, left alone.
        let mut host = FakeHost::new();
        host.processes = sccache_tree(Duration::from_secs(29 * 60));
        run_with_heal(
            target(&host, true, "cargo test"),
            failed(101, &broken_output()),
            view,
            || async { passed() },
        )
        .await;
        assert!(
            !host.calls().iter().any(|call| call == "restart sccache"),
            "a healthy server is never stopped: {:?}",
            host.calls()
        );

        // A stuck child, but the wrapper is not sccache: never restart.
        let mut host = FakeHost::new();
        host.wrapper = Some("/usr/local/bin/sccache-other".to_string());
        host.processes = sccache_tree(Duration::from_secs(31 * 60));
        run_with_heal(
            target(&host, true, "cargo test"),
            failed(101, &broken_output()),
            view,
            || async { passed() },
        )
        .await;
        assert!(
            !host.calls().iter().any(|call| call == "restart sccache"),
            "only an sccache wrapper justifies a restart: {:?}",
            host.calls()
        );
    }

    /// A server whose rustc children are young, or whose start time cannot be
    /// read, is healthy and left running.
    #[tokio::test]
    async fn leaves_a_healthy_sccache_server_running() {
        let processes = vec![
            ProcessInfo {
                pid: 10,
                parent_pid: 1,
                name: "sccache".to_string(),
                started: Some(now()),
            },
            ProcessInfo {
                pid: 11,
                parent_pid: 10,
                name: "rustc".to_string(),
                started: Some(now() - Duration::from_secs(60)),
            },
            ProcessInfo {
                pid: 12,
                parent_pid: 10,
                name: "rustc".to_string(),
                started: None,
            },
        ];
        assert!(
            !stuck_sccache(&processes, now()),
            "young and unreadable children are not stuck"
        );

        let mut host = FakeHost::new();
        host.processes = processes;
        run_with_heal(
            target(&host, true, "cargo test"),
            failed(101, &broken_output()),
            view,
            || async { passed() },
        )
        .await;
        assert!(
            !host.calls().iter().any(|call| call == "restart sccache"),
            "a healthy server is never stopped: {:?}",
            host.calls()
        );
    }

    /// The crate list comes from cargo metadata, and the clean carries the
    /// command's own manifest path and profile flags.
    #[test]
    fn reads_the_crate_list_from_cargo_metadata() {
        let metadata = "{\"packages\":[{\"name\":\"alpha\"},{\"name\":\"beta\"},\
                        {\"name\":\"gamma\"},{\"name\":\"alpha\"}]}";
        let packages = workspace_packages(metadata).expect("three packages");
        assert_eq!(
            packages,
            vec!["alpha".to_string(), "beta".to_string(), "gamma".to_string()],
            "in order and de-duplicated"
        );

        let command = "cargo test --manifest-path C:/proj/Cargo.toml --release";
        assert_eq!(
            clean_args(&packages, command),
            [
                "clean",
                "-p",
                "alpha",
                "-p",
                "beta",
                "-p",
                "gamma",
                "--manifest-path",
                "C:/proj/Cargo.toml",
                "--release",
            ]
            .map(str::to_string)
            .to_vec(),
            "every crate is cleaned in the command's own workspace"
        );
        assert_eq!(
            metadata_args(command),
            [
                "metadata",
                "--no-deps",
                "--format-version",
                "1",
                "--manifest-path",
                "C:/proj/Cargo.toml",
            ]
            .map(str::to_string)
            .to_vec()
        );
        assert_eq!(
            clean_args(&packages, "cargo test --target-dir target/lane-x --profile fast"),
            [
                "clean",
                "-p",
                "alpha",
                "-p",
                "beta",
                "-p",
                "gamma",
                "--target-dir",
                "target/lane-x",
                "--profile",
                "fast",
            ]
            .map(str::to_string)
            .to_vec(),
            "the lane's target folder and profile are carried over"
        );

        assert!(workspace_packages("{\"packages\":[]}").is_err(), "no packages is an error");
        assert!(workspace_packages("not json").is_err(), "bad JSON is an error");
    }

    /// The setting defaults to on and only a boolean false turns the heal off;
    /// a disabled heal makes no host call and no retry.
    #[tokio::test]
    async fn off_switch_in_checks_toml_disables_healing() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let coding = dir.path().join(".coding");
        let file = coding.join("checks.toml");
        assert!(
            load_heal_setting(dir.path()),
            "a missing checks.toml means on"
        );

        std::fs::create_dir_all(&coding).expect("create .coding");
        std::fs::write(&file, "[checks]\ncommands = [\"cargo test\"]\n").expect("write");
        assert!(load_heal_setting(dir.path()), "no [heal] table means on");

        std::fs::write(&file, "[heal]\nincremental_cache = false\n").expect("write");
        assert!(
            !load_heal_setting(dir.path()),
            "a boolean false turns the heal off"
        );

        std::fs::write(&file, "[heal]\nincremental_cache = \"no\"\n").expect("write");
        assert!(
            load_heal_setting(dir.path()),
            "a non-boolean value means on"
        );

        std::fs::write(&file, "[heal\n").expect("write");
        assert!(
            load_heal_setting(dir.path()),
            "an unreadable file means on"
        );

        let host = FakeHost::new();
        let retries = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&retries);
        let attempt = run_with_heal(
            target(&host, false, "cargo test"),
            failed(101, &broken_output()),
            view,
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async { passed() }
            },
        )
        .await;
        assert_eq!(attempt.note, None, "a disabled heal adds no note");
        assert_eq!(
            attempt.result.exit,
            Some(101),
            "the failure is reported as before"
        );
        assert!(
            host.calls().is_empty(),
            "a disabled heal makes no host call"
        );
        assert_eq!(retries.load(Ordering::SeqCst), 0, "nothing is retried");
    }
}
