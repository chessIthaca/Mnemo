// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

#![deny(warnings)]

//! Durable Phase 3 review and merge records plus local Git primitives.

use mnemo::project::git_seam::{Git, StatusEntry, Untracked};
use std::path::{Component, Path, PathBuf};
use std::process::Output;

use serde::{Deserialize, Serialize};

/// One lead review finding. Resolution evidence survives application restarts.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Finding {
    /// Stable identifier supplied by the reviewer.
    pub id: String,
    /// `high` or `low`.
    pub severity: String,
    /// Short finding title.
    pub title: String,
    /// Why the finding matters.
    pub detail: String,
    /// Repository-relative source path.
    pub file: String,
    /// One-based line, or zero when the finding is file-wide.
    pub line: u32,
    /// `open`, `fixed`, or `wontfix`.
    pub status: String,
    /// Commit that fixed the finding, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_commit: Option<String>,
    /// Verification or reasoning that closed the finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// Required explanation for `wontfix`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub justification: Option<String>,
    /// Optional kebab-case name for the kind of mistake this finding names,
    /// reused across reviews so the findings ledger can count recurrences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Optional place this kind of mistake could be stopped for good:
    /// `code`, `build`, `test`, or `review`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforce: Option<String>,
}

/// Structured lead-review evidence: the lead's own unanchored read of the
/// change plus the substantive assessments it must author itself, beyond the
/// worker's summary and test counts.
///
/// Every field carries a serde default so light reviews — which record only
/// the unanchored pass and the intent — and older records still decode.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewEvidence {
    /// The lead read the change itself first, unanchored to worker claims.
    #[serde(default)]
    pub unanchored_pass: bool,
    /// Why the work exists and what it was meant to achieve.
    #[serde(default)]
    pub intent: String,
    /// How the implementation actually reaches that goal. Required unless
    /// the change is light.
    #[serde(default)]
    pub execution: String,
    /// How the change fits the surrounding contracts, modules, and callers.
    /// Required unless the change is light.
    #[serde(default)]
    pub integration: String,
    /// How well the tests genuinely exercise the change. Required unless
    /// the change is light.
    #[serde(default)]
    pub test_quality: String,
    /// Residual risk the lead explicitly accepts. Required unless the
    /// change is light.
    #[serde(default)]
    pub residual_risk: String,
    /// The independent audit worker linked to the same reviewed tip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub independent_reviewer_id: Option<String>,
    /// The lead's written adjudication of that audit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_adjudication: Option<String>,
}

/// Require complete, substantive evidence for a lead review or merge gate.
///
/// A light lane (`lane.light`: a test or documentation-only diff, or at
/// most 60 changed lines, and never high-risk work) accepts the unanchored
/// diff pass and the intent alone; every other change keeps the full five
/// assessments, and the refusal says why the change is not light and names
/// the missing fields. `require_audit` additionally demands the
/// independent-audit linkage fields.
pub fn validate_review_evidence(
    evidence: &ReviewEvidence,
    require_audit: bool,
    lane: &ReviewLane,
) -> Result<(), String> {
    if !evidence.unanchored_pass {
        return Err(
            "review evidence must record an unanchored diff pass (unanchored_pass=true); read the change itself, not only the worker summary"
                .to_string(),
        );
    }
    if evidence.intent.trim().is_empty() {
        return Err(
            "review evidence 'intent' is empty; record a substantive assessment".to_string(),
        );
    }
    if !lane.light {
        let missing: Vec<&str> = [
            ("execution", &evidence.execution),
            ("integration", &evidence.integration),
            ("test_quality", &evidence.test_quality),
            ("residual_risk", &evidence.residual_risk),
        ]
        .into_iter()
        .filter(|(_, value)| value.trim().is_empty())
        .map(|(field, _)| field)
        .collect();
        if !missing.is_empty() {
            return Err(format!(
                "this change is not light ({}); record the missing evidence fields: {}",
                lane.reason,
                missing.join(", ")
            ));
        }
    }
    if require_audit {
        if evidence
            .independent_reviewer_id
            .as_deref()
            .unwrap_or("")
            .trim()
            .is_empty()
        {
            return Err(
                "high-risk reviews require an independent reviewer; dispatch one and link its audit"
                    .to_string(),
            );
        }
        if evidence
            .audit_adjudication
            .as_deref()
            .unwrap_or("")
            .trim()
            .is_empty()
        {
            return Err(
                "high-risk reviews require a written adjudication of the independent audit"
                    .to_string(),
            );
        }
    }
    Ok(())
}

/// The lead's review of one exact worker commit.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewRecord {
    /// Human/model-readable review summary.
    pub summary: String,
    /// Worker `HEAD` reviewed by the lead.
    pub tip: String,
    /// Unix epoch milliseconds.
    pub reviewed_at_ms: u128,
    /// Structured review evidence; legacy records decode without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<ReviewEvidence>,
    /// Which review lane accepted this review — `light review: …` when the
    /// change was light and `full review: …` otherwise, each with its
    /// reason. Reviews written before the lanes exist decode without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
}

/// The most changed lines (added plus deleted, by `git diff --numstat`) a
/// diff may carry and still review on the light lane.
const LIGHT_REVIEW_MAX_LINES: u64 = 60;

/// The review lane a diff lands in: a light change records the unanchored
/// diff pass and the intent alone; every other change keeps the full
/// five-part evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewLane {
    /// Whether the light lane applies.
    pub light: bool,
    /// Why the lane applies — the reason the review answer and the refusal
    /// error name.
    pub reason: String,
}

impl ReviewLane {
    /// The phrase the team_review answer reports: which lane applied and why.
    pub fn answer(&self) -> String {
        if self.light {
            format!("light review: {}", self.reason)
        } else {
            format!("full review: {}", self.reason)
        }
    }
}

/// Whether a diff path counts as a test file for the light lane — the
/// codegraph finish gate's `is_test_file` rule (private there): a `tests`
/// path component, or a file name containing `.test.` `.spec.` `_test.` or
/// `_tests.`.
fn lane_test_file(rel: &str) -> bool {
    let lower = rel.replace('\\', "/").to_ascii_lowercase();
    if lower.split('/').any(|component| component == "tests") {
        return true;
    }
    lower.rsplit('/').next().is_some_and(|name| {
        [".test.", ".spec.", "_test.", "_tests."]
            .iter()
            .any(|suffix| name.contains(suffix))
    })
}

/// How a changed path is classified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    /// A test file ([`lane_test_file`]).
    Test,
    /// A Markdown file that is not a test file.
    Doc,
    /// Anything else.
    Other,
}

/// One file of a `git diff --numstat base tip`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedPath {
    /// The path after the change, with `/` separators as Git prints them.
    pub path: String,
    /// For a rename or copy, the path before it.
    pub old_path: Option<String>,
    /// The classification of `path`.
    pub kind: ChangeKind,
    /// Whether Git reports the file as binary (`-` counts).
    pub binary: bool,
    /// Added plus deleted lines; 0 for a binary file.
    pub lines: u64,
}

impl ChangedPath {
    /// Whether the change touches Markdown files only: the path, and for a
    /// rename the old path too, end in `.md` (case-insensitive), and the file
    /// is not binary.
    pub fn is_markdown_only(&self) -> bool {
        let markdown = |path: &str| path.to_ascii_lowercase().ends_with(".md");
        !self.binary && markdown(&self.path) && self.old_path.as_deref().is_none_or(markdown)
    }
}

/// Split a numstat rename path (`a => b` or `dir/{a => b}/x`) into the old and
/// new path; `None` for a plain path.
fn split_rename(path: &str) -> Option<(String, String)> {
    if !path.contains(" => ") {
        return None;
    }
    if let (Some(open), Some(close)) = (path.find('{'), path.rfind('}')) {
        if open < close {
            let (prefix, suffix) = (&path[..open], &path[close + 1..]);
            let (old, new) = path[open + 1..close].split_once(" => ")?;
            let join = |middle: &str| format!("{prefix}{middle}{suffix}").replace("//", "/");
            return Some((join(old), join(new)));
        }
    }
    let (old, new) = path.split_once(" => ")?;
    Some((old.to_string(), new.to_string()))
}

/// Parse `git diff --numstat` output into the changed paths.
fn parse_changed_paths(numstat: &str) -> Vec<ChangedPath> {
    let mut changes = Vec::new();
    for line in numstat.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut columns = line.splitn(3, '\t');
        let (Some(added), Some(deleted), Some(raw)) =
            (columns.next(), columns.next(), columns.next())
        else {
            continue;
        };
        let (path, old_path) = match split_rename(raw) {
            Some((old, new)) => (new, Some(old)),
            None => (raw.to_string(), None),
        };
        let lower = path.to_ascii_lowercase();
        let kind = if lane_test_file(&lower) {
            ChangeKind::Test
        } else if lower.ends_with(".md") {
            ChangeKind::Doc
        } else {
            ChangeKind::Other
        };
        // `--numstat` prints `-` for binary files.
        let (binary, lines) = match (added.parse::<u64>(), deleted.parse::<u64>()) {
            (Ok(added), Ok(deleted)) => (false, added.saturating_add(deleted)),
            _ => (true, 0),
        };
        changes.push(ChangedPath {
            path,
            old_path,
            kind,
            binary,
            lines,
        });
    }
    changes
}

/// The files `git diff --numstat base tip` reports in the repository at
/// `root`, each classified. Shared by the review lane and the check skips.
pub async fn changed_paths(
    git: &dyn Git,
    root: &Path,
    base: &str,
    tip: &str,
) -> Result<Vec<ChangedPath>, String> {
    let numstat = git.diff_numstat(root, base, tip).await?;
    Ok(parse_changed_paths(numstat.trim()))
}

/// Whether the diff `base..tip` changes Markdown files only: at least one
/// file, every path (and rename source) ends in `.md`, none is binary. An
/// empty diff is not documentation-only.
pub async fn docs_only_change(
    git: &dyn Git,
    root: &Path,
    base: &str,
    tip: &str,
) -> Result<bool, String> {
    let changes = changed_paths(git, root, base, tip).await?;
    Ok(!changes.is_empty() && changes.iter().all(ChangedPath::is_markdown_only))
}

/// Decide the review lane for the diff `base..tip` in the repository at
/// `root`: light when the review risk is not `high` and every changed file
/// is a test or documentation file, or the diff carries at most 60 changed
/// lines in total. Binary files are never light.
pub async fn review_lane(
    git: &dyn Git,
    root: &Path,
    base: &str,
    tip: &str,
    review_risk: &str,
) -> Result<ReviewLane, String> {
    if review_risk == "high" {
        return Ok(ReviewLane {
            light: false,
            reason: "high-risk work is never light".to_string(),
        });
    }
    let changes = changed_paths(git, root, base, tip).await?;
    let mut files = 0u64;
    let mut test_files = 0u64;
    let mut doc_files = 0u64;
    let mut non_test_files = 0u64;
    let mut binary_files = 0u64;
    let mut changed_lines = 0u64;
    for change in &changes {
        files += 1;
        match change.kind {
            ChangeKind::Test => test_files += 1,
            ChangeKind::Doc => doc_files += 1,
            ChangeKind::Other => non_test_files += 1,
        }
        // A binary file is never light.
        if change.binary {
            binary_files += 1;
        } else {
            changed_lines += change.lines;
        }
    }
    if files == 0 {
        return Ok(ReviewLane {
            light: true,
            reason: "no changes since the diff base".to_string(),
        });
    }
    if binary_files > 0 {
        return Ok(ReviewLane {
            light: false,
            reason: format!(
                "the diff touches {binary_files} binary file(s); binary changes are never light"
            ),
        });
    }
    if non_test_files == 0 {
        let reason = if doc_files == 0 {
            "test-only change"
        } else if test_files == 0 {
            "documentation-only change"
        } else {
            "test and documentation change"
        };
        return Ok(ReviewLane {
            light: true,
            reason: reason.to_string(),
        });
    }
    if changed_lines <= LIGHT_REVIEW_MAX_LINES {
        let lines = if changed_lines == 1 { "line" } else { "lines" };
        return Ok(ReviewLane {
            light: true,
            reason: format!("small change ({changed_lines} changed {lines})"),
        });
    }
    let files_noun = if non_test_files == 1 { "file" } else { "files" };
    Ok(ReviewLane {
        light: false,
        reason: format!("{changed_lines} changed lines in {non_test_files} non-test {files_noun}"),
    })
}

/// A successful local merge and its optional later revert.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeRecord {
    /// Resulting merge commit on the lead branch.
    pub commit: String,
    /// Merged worker commit.
    pub worker_tip: String,
    /// Retained worker branch.
    pub branch: String,
    /// Local lead branch (never `main`).
    pub target: String,
    /// Exact-tip check names used by the merge gate.
    pub checks: Vec<String>,
    /// Review summary captured at merge time.
    pub review_summary: String,
    /// Review risk captured at merge time; absent on legacy records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_risk: Option<String>,
    /// Structured review evidence captured at merge time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_evidence: Option<ReviewEvidence>,
    /// Files changed relative to the merge commit's first parent.
    #[serde(default)]
    pub files: u64,
    /// Added lines relative to the merge commit's first parent.
    #[serde(default)]
    pub additions: u64,
    /// Deleted lines relative to the merge commit's first parent.
    #[serde(default)]
    pub deletions: u64,
    /// Actual serving model, or the selected model spec when unavailable.
    #[serde(default)]
    pub worker_model: Option<String>,
    /// Real worker token telemetry captured at merge time.
    #[serde(default)]
    pub worker_tokens: u64,
    /// Estimated cost in millionths of a dollar when pricing is configured.
    #[serde(default)]
    pub cost_micros: Option<u64>,
    /// Unix epoch milliseconds.
    pub merged_at_ms: u128,
    /// Local revert commit, if the merge was backed out before landing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert_commit: Option<String>,
}

/// Current Unix epoch milliseconds without exposing clocks in the record logic.
pub fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

/// Run Git without a shell in one repository and preserve diagnostics.
pub async fn git(root: &Path, args: &[&str]) -> Result<Output, String> {
    git_with_env(root, args, &[]).await
}

/// [`git`] with extra environment variables for the Git process (a fixed
/// author and committer, say).
pub async fn git_with_env(
    root: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Result<Output, String> {
    let mut command = tokio::process::Command::new("git");
    command.args(args).current_dir(root);
    command.envs(env.iter().copied());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .output()
        .await
        .map_err(|err| format!("could not run git in {}: {err}", root.display()))
}

/// Render a failed Git invocation with stderr/stdout for the durable error.
pub fn git_error(args: &[&str], output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    format!(
        "git {} failed: {}{}",
        args.join(" "),
        stderr,
        if stdout.is_empty() {
            String::new()
        } else {
            format!("\n{stdout}")
        }
    )
}

/// Read a successful Git stdout value.
pub async fn git_value(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = git(root, args).await?;
    if !output.status.success() {
        return Err(git_error(args, &output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// `git <args>` through the seam's passthrough, read like [`git_value`]:
/// trimmed stdout on success, git's error otherwise.
pub async fn run_value(git: &dyn Git, root: &Path, args: &[&str]) -> Result<String, String> {
    let output = git.run(root, args).await?;
    if !output.status.success() {
        return Err(git_error(args, &output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// `git merge-base <a> <b>` through the seam, as a value: two commits with no
/// shared history are an error, like a failed [`git_value`] call.
pub async fn merge_base_value(git: &dyn Git, root: &Path, a: &str, b: &str) -> Result<String, String> {
    git.merge_base(root, a, b)
        .await?
        .ok_or_else(|| format!("git merge-base {a} {b} failed: the commits share no history"))
}

/// `git status` entries as porcelain lines, one per entry, for messages that
/// quote the status.
pub fn status_text(entries: &[mnemo::project::git_seam::StatusEntry]) -> String {
    entries
        .iter()
        .map(mnemo::project::git_seam::StatusEntry::line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// [`run_value`] without the output.
pub async fn run_ok(git: &dyn Git, root: &Path, args: &[&str]) -> Result<(), String> {
    run_value(git, root, args).await.map(|_| ())
}

/// Hash the checkout's full content tree without touching its real index.
pub async fn content_tree(checkout: &Path) -> Result<String, String> {
    mnemo::project::git_ops::content_tree(checkout).await
}

/// Read the exact current commit of a checkout.
pub async fn tip(git: &dyn Git, root: &Path) -> Result<String, String> {
    Ok(git.head(root).await?)
}

/// Return `(files, additions, deletions)` introduced by a merge commit
/// relative to its first (lead-branch) parent.
pub async fn merge_diff_stats(
    git: &dyn Git,
    root: &Path,
    commit: &str,
) -> Result<(u64, u64, u64), String> {
    let numstat = git
        .diff_numstat(root, &format!("{commit}^1"), commit)
        .await?;
    Ok(parse_numstat(numstat.trim()))
}

fn parse_numstat(numstat: &str) -> (u64, u64, u64) {
    let mut stats = (0, 0, 0);
    for line in numstat.lines().filter(|line| !line.trim().is_empty()) {
        let mut columns = line.split('\t');
        let (Some(additions), Some(deletions), Some(_path)) =
            (columns.next(), columns.next(), columns.next())
        else {
            continue;
        };
        stats.0 += 1;
        stats.1 += additions.parse::<u64>().unwrap_or(0);
        stats.2 += deletions.parse::<u64>().unwrap_or(0);
    }
    stats
}

/// Require a clean checkout. Ignored files do not block integration.
pub async fn require_clean(git: &dyn Git, root: &Path, label: &str) -> Result<(), String> {
    if git.status(root, Untracked::Normal).await?.is_empty() {
        Ok(())
    } else {
        Err(format!("the {label} working tree must be clean"))
    }
}

/// The bookkeeping the lead keeps in the project: plan files
/// (`.coding/plans/`), the closing team review reports
/// (`.coding/reviews/`), memory knowledge records (`.coding/knowledge/`),
/// OpenSpec current-state specs and archives (`.coding/openspec/`), the
/// routing learnings bundle (`.coding/laya/`), and the backlog
/// (`.coding/backlog.jsonl`, which the Plans tab, the recurring-finding
/// proposals and the background mutation sweep append to at any time, with
/// the `.coding/backlog.tmp` its store writes before the rename), all
/// committed with the lead's own work.
const LEAD_BOOKKEEPING_PREFIXES: [&str; 7] = [
    ".coding/plans/",
    ".coding/reviews/",
    ".coding/knowledge/",
    ".coding/openspec/",
    ".coding/laya/",
    ".coding/backlog.jsonl",
    ".coding/backlog.tmp",
];

/// Whether `path`, relative to the project root, is one of the lead's own
/// bookkeeping files ([`LEAD_BOOKKEEPING_PREFIXES`]).
pub(crate) fn is_lead_bookkeeping(path: &str) -> bool {
    LEAD_BOOKKEEPING_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(prefix))
}

/// Require a clean lead checkout, ignoring its plan and knowledge bookkeeping: the lead
/// edits its plan while it works and commits it with its own changes, so a
/// dirty plan must not block integration. Worker checks stay strict
/// ([`require_clean`]).
pub async fn require_clean_lead(git: &dyn Git, root: &Path, label: &str) -> Result<(), String> {
    for (path, source) in status_entries(git, root).await? {
        if is_lead_bookkeeping(&path) && source.as_deref().is_none_or(is_lead_bookkeeping) {
            continue;
        }
        return Err(format!("the {label} working tree must be clean"));
    }
    Ok(())
}

/// The message of the commit [`commit_lead_bookkeeping`] makes of the lead's
/// own bookkeeping.
const LEAD_BOOKKEEPING_COMMIT: &str = "coding: bookkeeping";

/// Most `stage` calls [`commit_lead_bookkeeping`] makes when bookkeeping
/// paths keep vanishing between its status read and its stage.
const LEAD_BOOKKEEPING_STAGE_ATTEMPTS: usize = 3;

/// Commit the lead checkout's uncommitted bookkeeping paths
/// ([`is_lead_bookkeeping`]) as `coding: bookkeeping` and return the new
/// commit, or `None` when no bookkeeping path is dirty. The commit names
/// exactly the bookkeeping paths: a bookkeeping change that is already staged
/// is committed without being staged again, and every other change the lead
/// has staged stays staged as it was. A dirty source file stays dirty and
/// unstaged (a rename counts only when both sides are bookkeeping), and a
/// checkout on `main` is never committed to.
///
/// A temp file of an atomic write (a name ending in `.tmp`) is staged only
/// when it is deleted from the working tree, and committed only when its
/// staged status is a deletion, so a background writer's half-written file is
/// never committed while one committed by accident is still removed. A path
/// from the status read can be gone by the time `git add` runs (a background
/// writer renamed or deleted it), and git then stages nothing: the status is
/// read again and a vanished path earns another attempt, at most
/// [`LEAD_BOOKKEEPING_STAGE_ATTEMPTS`] stage calls in all. Any other git
/// error is returned unchanged. While a merge is in progress the commit is
/// refused before anything is staged, because git cannot commit by path
/// during a merge.
pub async fn commit_lead_bookkeeping(
    git: &dyn Git,
    root: &Path,
) -> Result<Option<String>, String> {
    // Git cannot name the lead branch (a folder that is no repository) or
    // names it `main`: there is no bookkeeping to commit, and the caller's own
    // project check reports a non-repository.
    let Ok(branch) = git.current_branch(root).await else {
        return Ok(None);
    };
    if branch.as_deref() == Some("main") {
        return Ok(None);
    }
    let first = git.status(root, Untracked::All).await?;
    let on_disk = |path: &str| root.join(path).symlink_metadata().is_ok();
    let mut to_stage = bookkeeping_paths_to_stage(&first);
    if to_stage.is_empty() && bookkeeping_paths_to_commit(&first, &[], on_disk).is_empty() {
        return Ok(None);
    }
    if git.merge_in_progress(root).await? {
        return Err(
            "a merge is in progress in the lead checkout; finish it or run git merge --abort, then retry"
                .to_string(),
        );
    }
    let mut staged: Vec<String> = Vec::new();
    let mut attempt = 1;
    while !to_stage.is_empty() {
        let refs: Vec<&str> = to_stage.iter().map(String::as_str).collect();
        let error = match git.stage(root, &refs).await {
            Ok(()) => {
                staged = to_stage.clone();
                break;
            }
            Err(error) => error,
        };
        // The last attempt reports its error without another status read.
        if attempt >= LEAD_BOOKKEEPING_STAGE_ATTEMPTS {
            return Err(error.to_string());
        }
        attempt += 1;
        // A failing re-read leaves git's own stage error to be reported.
        let Ok(fresh) = git.status(root, Untracked::All).await else {
            return Err(error.to_string());
        };
        let remaining = bookkeeping_paths_to_stage(&fresh);
        // Only a path of the failed list that is gone from the fresh status
        // earns a retry; every path still listed means the error is real.
        if to_stage.iter().all(|path| remaining.contains(path)) {
            return Err(error.to_string());
        }
        to_stage = remaining;
    }
    // The paths to commit come from the status after the staging; nothing was
    // staged when there was nothing to stage or every path vanished.
    let status = if staged.is_empty() {
        first
    } else {
        git.status(root, Untracked::All).await?
    };
    let paths = bookkeeping_paths_to_commit(&status, &staged, on_disk);
    if paths.is_empty() {
        return Ok(None);
    }
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    Ok(Some(
        git.commit_paths(root, LEAD_BOOKKEEPING_COMMIT, &refs)
            .await?,
    ))
}

/// The bookkeeping paths of `entries` that still need staging: a change whose
/// second status letter is not a space. An entry whose second letter is a
/// space is already fully staged and is never staged again, since `git add`
/// fails on a path that is only a staged deletion. A temp file of an atomic
/// write (a name ending in `.tmp`) is staged only when git reports it deleted
/// from the working tree.
fn bookkeeping_paths_to_stage(entries: &[StatusEntry]) -> Vec<String> {
    let mut paths = Vec::new();
    for entry in entries {
        let (_, worktree) = status_letters(&entry.code);
        if !is_bookkeeping_entry(entry) || worktree == ' ' {
            continue;
        }
        if entry.path.ends_with(".tmp") && worktree != 'D' {
            continue;
        }
        paths.push(entry.path.clone());
    }
    paths
}

/// Whether `entry` names the lead's own bookkeeping: its path and its rename
/// or copy source, when it has one, are bookkeeping paths.
fn is_bookkeeping_entry(entry: &StatusEntry) -> bool {
    is_lead_bookkeeping(&entry.path)
        && entry.orig_path.as_deref().is_none_or(is_lead_bookkeeping)
}

/// The two status letters of a porcelain entry as `(index, working tree)`;
/// a short code reads a missing letter as a space rather than panicking.
fn status_letters(code: &str) -> (char, char) {
    let mut letters = code.chars();
    (
        letters.next().unwrap_or(' '),
        letters.next().unwrap_or(' '),
    )
}

/// The paths of `entries` to commit by path, each once. An entry is taken
/// when git holds a staged change for it (the first status letter is neither
/// a space nor `?`) and it is bookkeeping, or its path is one of `staged` (the
/// paths the caller just staged, which git may now report as the bookkeeping
/// side of a rename whose source lies outside the bookkeeping). A rename (`R`
/// as first status letter) also names its source path when that is
/// bookkeeping.
///
/// A temp file of an atomic write is taken only when its staged status is a
/// deletion. A staged deletion is left out when its file is still on disk
/// (`on_disk`), because a commit by path would read the file from the working
/// tree and put it back. A case-only rename (`R` whose source equals its path
/// apart from ASCII letter case) is skipped entirely when `on_disk` still
/// resolves its source, because git refuses to commit both names as aliases
/// on a case-insensitive file system.
fn bookkeeping_paths_to_commit(
    entries: &[StatusEntry],
    staged: &[String],
    on_disk: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for entry in entries {
        let (index, _) = status_letters(&entry.code);
        if index == ' ' || index == '?' {
            continue;
        }
        let just_staged = staged.iter().any(|path| path == &entry.path);
        if !is_bookkeeping_entry(entry) && !just_staged {
            continue;
        }
        if entry.path.ends_with(".tmp") && index != 'D' {
            continue;
        }
        if index == 'D' && on_disk(&entry.path) {
            continue;
        }
        if index == 'R' {
            if let Some(source) = entry.orig_path.as_deref() {
                if source.eq_ignore_ascii_case(&entry.path) && on_disk(source) {
                    continue;
                }
            }
        }
        push_once(&mut paths, &entry.path);
        if index == 'R' {
            if let Some(source) = entry.orig_path.as_deref() {
                if is_lead_bookkeeping(source) && !on_disk(source) {
                    push_once(&mut paths, source);
                }
            }
        }
    }
    paths
}

/// Push `path` unless it is already listed.
fn push_once(paths: &mut Vec<String>, path: &str) {
    if !paths.iter().any(|known| known == path) {
        paths.push(path.to_string());
    }
}

/// Every entry of `git status --porcelain -z -uall` as `(path, rename or copy
/// source)`; the source is `None` for any other change.
async fn status_entries(
    git: &dyn Git,
    root: &Path,
) -> Result<Vec<(String, Option<String>)>, String> {
    Ok(git
        .status(root, Untracked::All)
        .await?
        .into_iter()
        .map(|entry| (entry.path, entry.orig_path))
        .collect())
}

/// Every uncommitted path of a checkout (modified, added, deleted or
/// untracked), in porcelain order, each once. Gitignored paths (`target/`
/// included) never appear: `git status` leaves them out. A rename lists its
/// new path.
pub async fn uncommitted_files(git: &dyn Git, root: &Path) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    for (path, _) in status_entries(git, root).await? {
        if !files.contains(&path) {
            files.push(path);
        }
    }
    Ok(files)
}

/// The lead checkout's uncommitted paths (modified, added or untracked) under
/// `.coding/`, leaving out the bookkeeping Mnemo serves from the lead's own
/// store ([`LEAD_BOOKKEEPING_PREFIXES`]). A rename counts when either side
/// qualifies. Porcelain order, each path once.
pub async fn uncommitted_lead_files(git: &dyn Git, root: &Path) -> Result<Vec<String>, String> {
    let counts = |path: &str| path.starts_with(".coding/") && !is_lead_bookkeeping(path);
    let mut files = Vec::new();
    for (path, source) in status_entries(git, root).await? {
        for candidate in std::iter::once(path).chain(source) {
            if counts(&candidate) && !files.contains(&candidate) {
                files.push(candidate);
            }
        }
    }
    Ok(files)
}

/// Resolve an existing, canonical, symlink-free review-edit source file inside
/// the worker worktree.
pub fn review_file(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let path = Path::new(relative);
    let blocked_dir = path.components().any(|part| {
        let Component::Normal(part) = part else {
            return false;
        };
        matches!(
            part.to_string_lossy().to_ascii_lowercase().as_str(),
            ".git"
                | ".coding"
                | ".github"
                | "test"
                | "tests"
                | "benches"
                | "node_modules"
                | "target"
                | "dist"
        )
    });
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let test_file = file_name.contains(".test.")
        || file_name.contains(".spec.")
        || path
            .file_stem()
            .map(|stem| {
                let stem = stem.to_string_lossy().to_ascii_lowercase();
                stem.ends_with("_test") || stem.ends_with("_tests")
            })
            .unwrap_or(false);
    let blocked_extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "json"
                    | "jsonl"
                    | "toml"
                    | "yaml"
                    | "yml"
                    | "lock"
                    | "sql"
                    | "graphql"
                    | "gql"
                    | "proto"
            )
        })
        .unwrap_or(true);
    if path.is_absolute()
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        || blocked_dir
        || test_file
        || blocked_extension
    {
        return Err(
            "review_fix requires an existing repository-relative non-test source file".to_string(),
        );
    }
    let candidate = root.join(path);
    let canonical_root = root
        .canonicalize()
        .map_err(|err| format!("could not resolve the worker worktree: {err}"))?;
    let canonical = candidate
        .canonicalize()
        .map_err(|err| format!("review_fix target must be an existing source file: {err}"))?;
    if canonical != canonical_root.join(path) {
        return Err("review_fix must not follow symlinks".to_string());
    }
    Ok(canonical)
}

/// Validate finding identifiers and terminal-state explanations.
pub fn validate_findings(findings: &[Finding]) -> Result<(), String> {
    let mut ids = std::collections::HashSet::new();
    for finding in findings {
        if finding.id.trim().is_empty() || finding.title.trim().is_empty() {
            return Err("every finding needs an id and title".to_string());
        }
        if finding.detail.trim().is_empty() || finding.file.trim().is_empty() {
            return Err(format!("finding '{}' needs detail and a file", finding.id));
        }
        if !ids.insert(finding.id.as_str()) {
            return Err(format!("duplicate finding id '{}'", finding.id));
        }
        if !matches!(finding.severity.as_str(), "high" | "low") {
            return Err(format!(
                "finding '{}' has an invalid severity \"{}\" (allowed: {})",
                finding.id,
                finding.severity,
                FINDING_SEVERITIES.join(", ")
            ));
        }
        if let Some(category) = &finding.category {
            if !is_kebab_slug(category) {
                return Err(format!(
                    "finding '{}': category must be kebab-case, 3-40 chars",
                    finding.id
                ));
            }
        }
        if let Some(enforce) = &finding.enforce {
            if !FINDING_ENFORCEMENTS.contains(&enforce.as_str()) {
                return Err(format!(
                    "finding '{}': enforce must be code, build, test or review",
                    finding.id
                ));
            }
        }
        match finding.status.as_str() {
            "open" => {}
            "fixed" if finding.evidence.as_deref().unwrap_or("").trim().is_empty() => {
                return Err(format!("finding '{}' needs fixed evidence", finding.id));
            }
            "wontfix"
                if finding
                    .justification
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .is_empty() =>
            {
                return Err(format!(
                    "finding '{}' needs a wontfix justification",
                    finding.id
                ));
            }
            "fixed" | "wontfix" => {}
            _ => {
                return Err(format!(
                    "finding '{}' has an invalid status \"{}\" (allowed: {})",
                    finding.id,
                    finding.status,
                    FINDING_STATUSES.join(", ")
                ))
            }
        }
    }
    Ok(())
}

/// Allowed finding severities, in the order the tool schema lists them.
pub const FINDING_SEVERITIES: [&str; 2] = ["high", "low"];
/// Allowed finding statuses.
pub const FINDING_STATUSES: [&str; 3] = ["open", "fixed", "wontfix"];
/// Allowed places a recurring kind of mistake can be stopped for good, in the
/// order the tool schema lists them.
pub const FINDING_ENFORCEMENTS: [&str; 4] = ["code", "build", "test", "review"];

/// Whether `slug` is a kebab-case category slug: 3-40 characters of lowercase
/// ASCII letters and digits, single hyphens between them, no edge hyphen.
fn is_kebab_slug(slug: &str) -> bool {
    let length = slug.chars().count();
    if !(3..=40).contains(&length) {
        return false;
    }
    slug.split('-').all(|part| {
        !part.is_empty() && part.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    })
}

/// Parse a reviewer's `findings` array leniently: common field aliases map to
/// the canonical names (`path` → `file`, `description`/`message` → `detail`),
/// `status` defaults to `open`, `line` to 0, a missing `id` derives from the
/// file and title (stable across re-reviews), and well-known severity words
/// map to `high`/`low`. Every remaining problem is reported in one error, one
/// `findings[i].field` line each, with the allowed values for enums.
pub fn parse_findings(value: &serde_json::Value) -> Result<Vec<Finding>, String> {
    use serde_json::Value;
    let Some(items) = value.as_array() else {
        return Err("findings: must be an array of finding objects".to_string());
    };
    let mut errors = Vec::new();
    let mut findings = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            errors.push(format!("findings[{i}]: must be an object"));
            continue;
        };
        let text = |names: &[&str]| -> Option<String> {
            names.iter().find_map(|name| {
                obj.get(*name)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
        };
        let title = text(&["title", "summary", "name"]);
        let detail = text(&["detail", "description", "message", "body", "details"]);
        let file = text(&["file", "path", "file_path", "filename"]);
        for (present, field) in [
            (title.is_some(), "title"),
            (detail.is_some(), "detail (why it matters)"),
            (file.is_some(), "file (repository-relative path)"),
        ] {
            if !present {
                let (name, hint) = field.split_once(' ').unwrap_or((field, ""));
                let hint = if hint.is_empty() {
                    String::new()
                } else {
                    format!(" {hint}")
                };
                errors.push(format!("findings[{i}].{name}: required{hint}"));
            }
        }
        let severity = match text(&["severity", "priority"]) {
            None => {
                errors.push(format!(
                    "findings[{i}].severity: required (allowed: {})",
                    FINDING_SEVERITIES.join(", ")
                ));
                None
            }
            Some(raw) => match raw.to_ascii_lowercase().as_str() {
                "high" | "blocking" | "blocker" | "critical" | "major" | "error" | "must" => {
                    Some("high")
                }
                "low" | "minor" | "nit" | "info" | "warning" | "suggestion" | "should" => {
                    Some("low")
                }
                _ => {
                    errors.push(format!(
                        "findings[{i}].severity: invalid \"{raw}\" (allowed: {})",
                        FINDING_SEVERITIES.join(", ")
                    ));
                    None
                }
            },
        };
        let status = text(&["status"])
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "open".to_string());
        if !FINDING_STATUSES.contains(&status.as_str()) {
            errors.push(format!(
                "findings[{i}].status: invalid \"{status}\" (allowed: {})",
                FINDING_STATUSES.join(", ")
            ));
        }
        let line = match obj.get("line") {
            None | Some(Value::Null) => 0,
            Some(v) => match v
                .as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            {
                Some(n) => u32::try_from(n).unwrap_or(0),
                None => {
                    errors.push(format!(
                        "findings[{i}].line: must be a non-negative integer"
                    ));
                    0
                }
            },
        };
        let (Some(title), Some(detail), Some(file), Some(severity)) =
            (title, detail, file, severity)
        else {
            continue;
        };
        let id = text(&["id"]).unwrap_or_else(|| derived_finding_id(&file, &title));
        findings.push(Finding {
            id,
            severity: severity.to_string(),
            title,
            detail,
            file,
            line,
            status,
            fix_commit: text(&["fix_commit"]),
            evidence: text(&["evidence"]),
            justification: text(&["justification"]),
            category: text(&["category"]),
            enforce: text(&["enforce"]),
        });
    }
    if errors.is_empty() {
        Ok(findings)
    } else {
        Err(format!("invalid findings:\n{}", errors.join("\n")))
    }
}

/// A short id from a finding's file and title (FNV-1a), so re-reviewing the
/// same finding without an explicit id keeps its identity.
fn derived_finding_id(file: &str, title: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in file
        .bytes()
        .chain([0])
        .chain(title.to_ascii_lowercase().bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("f-{:08x}", hash as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Renames, binaries and non-Markdown files all keep a diff from being
    /// Markdown-only; plain and case-insensitive `.md` paths are.
    #[test]
    fn markdown_only_classification_reads_renames_and_binaries() {
        let only = |numstat: &str| {
            let changes = parse_changed_paths(numstat);
            !changes.is_empty() && changes.iter().all(ChangedPath::is_markdown_only)
        };
        assert!(only("1\t2\tREADME.md\n0\t3\tdocs/Notes.MD\n"));
        assert!(only("0\t0\tdocs/{a.md => b.md}\n"));
        assert!(!only("0\t0\tdocs/{a.md => b.rs}\n"));
        assert!(!only("0\t0\tsrc/{a.rs => b.md}\n"));
        assert!(!only("0\t0\ta.rs => b.md\n"));
        assert!(!only("-\t-\timg.md\n"));
        assert!(!only("1\t0\tREADME.md\n1\t0\tsrc/a.rs\n"));
        assert!(!only(""));
        let moved = parse_changed_paths("0\t0\t{old => new}/x.md\n");
        assert_eq!(moved[0].path, "new/x.md");
        assert_eq!(moved[0].old_path.as_deref(), Some("old/x.md"));
    }

    #[test]
    fn parse_findings_normalizes_aliases_and_defaults() {
        let parsed = parse_findings(&serde_json::json!([{
            "title": "default import",
            "description": "game.js exports a named Game",
            "path": "src/main.js",
            "severity": "blocking"
        }]))
        .expect("aliases and defaults");
        let f = &parsed[0];
        assert_eq!(
            (f.file.as_str(), f.detail.as_str()),
            ("src/main.js", "game.js exports a named Game")
        );
        assert_eq!(
            (f.severity.as_str(), f.status.as_str(), f.line),
            ("high", "open", 0)
        );
        assert!(f.id.starts_with("f-"), "{}", f.id);
        let again = parse_findings(&serde_json::json!([{
            "title": "Default import", "detail": "x", "file": "src/main.js", "severity": "low"
        }]))
        .unwrap();
        assert_eq!(again[0].id, f.id, "derived id is stable across re-reviews");
    }

    #[test]
    fn parse_findings_reports_every_problem_at_once() {
        let err = parse_findings(&serde_json::json!([
            {"title": "a", "severity": "urgent", "status": "done"},
            "not an object"
        ]))
        .expect_err("invalid");
        for expected in [
            "findings[0].detail: required",
            "findings[0].file: required",
            "findings[0].severity: invalid \"urgent\" (allowed: high, low)",
            "findings[0].status: invalid \"done\" (allowed: open, fixed, wontfix)",
            "findings[1]: must be an object",
        ] {
            assert!(err.contains(expected), "missing {expected:?} in {err}");
        }
    }

    #[test]
    fn parse_findings_keeps_category_and_enforce() {
        let parsed = parse_findings(&serde_json::json!([{
            "title": "vacuous assert",
            "detail": "asserts true",
            "file": "src/lib.rs",
            "severity": "low",
            "category": "vacuous-test",
            "enforce": "test"
        }]))
        .expect("category and enforce");
        assert_eq!(parsed[0].category.as_deref(), Some("vacuous-test"));
        assert_eq!(parsed[0].enforce.as_deref(), Some("test"));
    }

    fn finding(status: &str) -> Finding {
        Finding {
            id: "F-1".into(),
            severity: "low".into(),
            title: "Example".into(),
            detail: "Detail".into(),
            file: "src/lib.rs".into(),
            line: 1,
            status: status.into(),
            fix_commit: None,
            evidence: None,
            justification: None,
            category: None,
            enforce: None,
        }
    }

    #[test]
    fn finding_category_must_be_kebab_case() {
        let mut tested = finding("open");
        for bad in ["Vacuous_Test", "ab", "vacuous--test", "-vacuous", ""] {
            tested.category = Some(bad.to_string());
            let err = validate_findings(&[tested.clone()]).expect_err("a bad category");
            assert_eq!(
                err, "finding 'F-1': category must be kebab-case, 3-40 chars",
                "for {bad:?}"
            );
        }
        tested.category = Some("a".repeat(41));
        validate_findings(&[tested.clone()]).expect_err("41 characters is too long");
        tested.category = Some("docs-out-of-sync".to_string());
        validate_findings(&[tested]).expect("a kebab-case category is accepted");
    }

    #[test]
    fn finding_enforce_must_be_known() {
        let mut tested = finding("open");
        tested.enforce = Some("lint".to_string());
        let err = validate_findings(&[tested.clone()]).expect_err("an unknown enforcement");
        assert_eq!(
            err,
            "finding 'F-1': enforce must be code, build, test or review"
        );
        for offered in FINDING_ENFORCEMENTS {
            tested.enforce = Some(offered.to_string());
            validate_findings(&[tested.clone()]).expect("an offered enforcement is accepted");
        }
    }
    #[test]
    fn legacy_finding_decodes_without_category() {
        let legacy = serde_json::json!({
            "id": "F-1",
            "severity": "low",
            "title": "an old finding",
            "detail": "recorded before categories existed",
            "file": "src/lib.rs",
            "line": 0,
            "status": "open"
        });
        let decoded: Finding = serde_json::from_value(legacy).expect("an old finding decodes");
        assert_eq!((decoded.category, decoded.enforce), (None, None));
    }

    #[test]
    fn review_paths_cannot_escape_or_change_project_metadata_or_tests() {
        let root = tempfile::tempdir().expect("worktree");
        std::fs::create_dir_all(root.path().join("src")).expect("source dir");
        std::fs::write(root.path().join("src/lib.rs"), "pub fn source() {}\n").expect("source");
        assert!(review_file(root.path(), "../lead.rs").is_err());
        assert!(review_file(root.path(), "package.json").is_err());
        assert!(review_file(root.path(), "tests/regression.rs").is_err());
        assert!(review_file(root.path(), "src/component.test.ts").is_err());
        assert!(review_file(root.path(), ".coding/plans/example.rs").is_err());
        assert!(review_file(root.path(), "src/missing.rs").is_err());
        assert_eq!(
            review_file(root.path(), "src/lib.rs").expect("source"),
            root.path()
                .join("src/lib.rs")
                .canonicalize()
                .expect("canonical source")
        );
    }

    #[test]
    fn review_paths_reject_symlink_targets() {
        #[cfg(unix)]
        use std::os::unix::fs::symlink as symlink_file;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_file;

        let root = tempfile::tempdir().expect("worktree");
        let outside = tempfile::tempdir().expect("outside");
        std::fs::create_dir_all(root.path().join("src")).expect("source dir");
        std::fs::write(outside.path().join("lead.rs"), "pub fn lead() {}\n")
            .expect("outside source");
        if symlink_file(
            outside.path().join("lead.rs"),
            root.path().join("src/lib.rs"),
        )
        .is_ok()
        {
            assert!(review_file(root.path(), "src/lib.rs").is_err());
        }
    }

    #[test]
    fn wontfix_requires_written_justification() {
        let finding = finding("wontfix");
        assert!(validate_findings(&[finding])
            .expect_err("justification")
            .contains("justification"));
    }

    #[test]
    fn fixed_findings_need_valid_severity_and_evidence() {
        let mut fixed = finding("fixed");
        fixed.severity = "critical".into();
        assert!(validate_findings(&[fixed.clone()])
            .expect_err("invalid severity")
            .contains("severity"));
        fixed.severity = "high".into();
        assert!(validate_findings(&[fixed.clone()])
            .expect_err("fixed evidence")
            .contains("evidence"));
        fixed.evidence = Some("regression test passes on the fix commit".into());
        validate_findings(&[fixed]).expect("fully evidenced fixed finding");
    }

    /// Complete evidence: an unanchored pass plus five substantive assessments.
    fn evidence() -> ReviewEvidence {
        ReviewEvidence {
            unanchored_pass: true,
            intent: "the worker implements the scoped brief".into(),
            execution: "the change flows through the documented path".into(),
            integration: "the module fits the surrounding runtime".into(),
            test_quality: "the regression reproduces the defect before the fix".into(),
            residual_risk: "no residual risk beyond the reviewed diff".into(),
            independent_reviewer_id: None,
            audit_adjudication: None,
        }
    }

    #[test]
    fn legacy_reviews_decode_without_evidence() {
        let review: ReviewRecord = serde_json::from_value(serde_json::json!({
            "summary": "old-style review",
            "tip": "abc123",
            "reviewed_at_ms": 7
        }))
        .expect("legacy review decodes");
        assert_eq!(review.summary, "old-style review");
        assert!(review.evidence.is_none());
        assert!(review.lane.is_none());
    }

    /// The evidence wire contract the review gate persists and reads back: the
    /// six keys and their values, pinned against a literal map. Round-tripping
    /// through the same serde types is symmetric, so a renamed field
    /// (`intent` → `intentText`) would only show up here.
    #[test]
    fn review_evidence_round_trips() {
        let review = ReviewRecord {
            summary: "review".into(),
            tip: "abc123".into(),
            reviewed_at_ms: 7,
            evidence: Some(evidence()),
            lane: Some("light review: test-only change".into()),
        };
        let value = serde_json::to_value(&review).expect("review JSON");
        assert_eq!(
            value.get("evidence").expect("an evidence object"),
            &serde_json::json!({
                "unanchored_pass": true,
                "intent": "the worker implements the scoped brief",
                "execution": "the change flows through the documented path",
                "integration": "the module fits the surrounding runtime",
                "test_quality": "the regression reproduces the defect before the fix",
                "residual_risk": "no residual risk beyond the reviewed diff",
            }),
            "the evidence wire keys and values: a rename loses the assessment"
        );
        let restored: ReviewRecord =
            serde_json::from_value(value).expect("evidence round-trips");
        assert_eq!(restored, review);
    }

    #[test]
    fn merge_records_decode_without_legacy_evidence() {
        let merged: MergeRecord = serde_json::from_value(serde_json::json!({
            "commit": "def456",
            "worker_tip": "abc123",
            "branch": "wt/agent-00000001",
            "target": "wt/lead",
            "checks": ["cargo test --workspace"],
            "review_summary": "reviewed",
            "merged_at_ms": 9
        }))
        .expect("legacy merge record decodes");
        assert!(merged.review_risk.is_none());
        assert!(merged.review_evidence.is_none());
    }

    /// A lane for the gate tests: a diff too large for the light lane.
    fn full_lane() -> ReviewLane {
        ReviewLane {
            light: false,
            reason: "62 changed lines in 3 non-test files".to_string(),
        }
    }

    /// A lane for the gate tests: a test-only diff.
    fn light_lane() -> ReviewLane {
        ReviewLane {
            light: true,
            reason: "test-only change".to_string(),
        }
    }

    #[test]
    fn unanchored_or_empty_evidence_is_rejected() {
        let mut missing_pass = evidence();
        missing_pass.unanchored_pass = false;
        assert!(validate_review_evidence(&missing_pass, false, &full_lane())
            .expect_err("an anchored-only review is not substantive")
            .contains("unanchored"));

        let mut empty_intent = evidence();
        empty_intent.intent = "   ".into();
        // Intent is required on both lanes.
        assert!(validate_review_evidence(&empty_intent, false, &light_lane())
            .expect_err("empty intent is not substantive")
            .contains("intent"));

        let mut empty_risk = evidence();
        empty_risk.residual_risk = String::new();
        assert!(validate_review_evidence(&empty_risk, false, &full_lane())
            .expect_err("empty residual risk is not substantive")
            .contains("residual_risk"));

        // Complete evidence passes on both lanes.
        validate_review_evidence(&evidence(), false, &full_lane())
            .expect("complete evidence passes");
        validate_review_evidence(&evidence(), false, &light_lane())
            .expect("complete evidence also passes on the light lane");
    }

    #[test]
    fn high_risk_evidence_requires_an_audit_linkage_when_demanded() {
        assert!(validate_review_evidence(&evidence(), true, &full_lane())
            .expect_err("an unlinked review is incomplete")
            .contains("independent reviewer"));
        let mut linked = evidence();
        linked.independent_reviewer_id = Some("audit0001".into());
        assert!(validate_review_evidence(&linked, true, &full_lane())
            .expect_err("an unadjudicated audit is incomplete")
            .contains("adjudication"));
        linked.audit_adjudication = Some("the audit confirmed the reviewed tip".into());
        validate_review_evidence(&linked, true, &full_lane()).expect("audited evidence passes");
        // The base contract never demands the audit fields.
        validate_review_evidence(&evidence(), false, &full_lane())
            .expect("standard evidence passes");
    }

    /// `git` for the lane fixtures, without the phase-3 error mapping.
    async fn run_git(root: &Path, args: &[&str]) {
        let output = git(root, args).await.expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// A tiny repository whose diff `base..tip` is exactly one commit of
    /// `changes`, so the light-lane decision sees a known diff.
    async fn lane_repo(changes: &[(&str, String)]) -> (tempfile::TempDir, String, String) {
        let root = tempfile::tempdir().expect("repo");
        run_git(root.path(), &["init", "-b", "main"]).await;
        run_git(root.path(), &["config", "user.name", "Lane Test"]).await;
        run_git(root.path(), &["config", "user.email", "lane@example.invalid"]).await;
        std::fs::write(root.path().join("seed.md"), "seed\n").expect("seed file");
        run_git(root.path(), &["add", "seed.md"]).await;
        run_git(root.path(), &["commit", "-m", "seed"]).await;
        let base = git_value(root.path(), &["rev-parse", "HEAD"])
            .await
            .expect("diff base");
        for (path, contents) in changes {
            let file = root.path().join(path);
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir).expect("change directory");
            }
            std::fs::write(&file, contents).expect("write the change");
        }
        run_git(root.path(), &["add", "."]).await;
        run_git(root.path(), &["commit", "-m", "change"]).await;
        let tip = git_value(root.path(), &["rev-parse", "HEAD"])
            .await
            .expect("diff tip");
        (root, base, tip)
    }

    #[tokio::test]
    async fn small_change_is_light() {
        // A source file with 60 changed lines — the light-lane maximum — is
        // still a small change, and the answer says which lane applied.
        let (root, base, tip) =
            lane_repo(&[("src/lib.rs", "pub fn small() {}\n".repeat(60))]).await;
        let lane = review_lane(&mnemo::project::git_seam::CliGit, root.path(), &base, &tip, "standard")
            .await
            .expect("decide the lane");
        assert!(lane.light, "{}", lane.reason);
        assert_eq!(lane.reason, "small change (60 changed lines)");
        assert_eq!(
            lane.answer(),
            "light review: small change (60 changed lines)"
        );
    }

    #[tokio::test]
    async fn high_risk_is_never_light() {
        // The same test-only diff: light at standard risk, never at high.
        let (root, base, tip) =
            lane_repo(&[("src/app.test.ts", "it('works', () => {});\n".to_string())]).await;
        let standard = review_lane(&mnemo::project::git_seam::CliGit, root.path(), &base, &tip, "standard")
            .await
            .expect("decide the standard lane");
        assert!(standard.light, "{}", standard.reason);
        assert_eq!(standard.reason, "test-only change");
        let high = review_lane(&mnemo::project::git_seam::CliGit, root.path(), &base, &tip, "high")
            .await
            .expect("decide the high-risk lane");
        assert!(!high.light, "{}", high.reason);
        assert!(high.reason.contains("high-risk"), "{}", high.reason);
        assert!(high.answer().starts_with("full review: "), "{}", high.answer());
    }

    #[test]
    fn light_evidence_decodes_without_the_optional_fields() {
        // A light review persists only the unanchored pass and the intent;
        // the record must still decode, and the gate must accept it.
        let light: ReviewEvidence = serde_json::from_value(serde_json::json!({
            "unanchored_pass": true,
            "intent": "the diff only pins the fixed behavior"
        }))
        .expect("light evidence decodes");
        assert_eq!(light.execution, "");
        assert_eq!(light.residual_risk, "");
        validate_review_evidence(&light, false, &light_lane())
            .expect("the light lane accepts the unanchored pass and the intent alone");
        // The four assessments stay required on the full lane, and the
        // refusal says why the change is not light and names what is missing.
        let full = validate_review_evidence(&light, false, &full_lane())
            .expect_err("a non-light change needs the full evidence");
        assert!(full.contains("62"), "{full}");
        assert!(full.contains("non-test"), "{full}");
        for field in ["execution", "integration", "test_quality", "residual_risk"] {
            assert!(full.contains(field), "{full}");
        }
    }

    #[test]
    fn missing_unanchored_pass_is_refused_even_when_light() {
        // The unanchored diff pass is the one requirement the light lane keeps.
        let mut no_pass = evidence();
        no_pass.unanchored_pass = false;
        let refused = validate_review_evidence(&no_pass, false, &light_lane())
            .expect_err("the light lane still needs the unanchored pass");
        assert!(refused.contains("unanchored"), "{refused}");
    }

    #[test]
    fn the_learnings_bundle_is_lead_bookkeeping() {
        assert!(is_lead_bookkeeping(".coding/laya/dispatch_routing.jsonl"));
    }

    /// The backlog is appended to behind the lead's back (the background
    /// mutation sweep, plan a4cdac51): a dirty backlog alone must never make
    /// a merge refuse the lead checkout.
    #[tokio::test]
    async fn a_dirty_backlog_alone_keeps_the_lead_clean() {
        crate::mnemo2::test_budget::within_budget("a_dirty_backlog_alone_keeps_the_lead_clean", async move {
            assert!(is_lead_bookkeeping(".coding/backlog.jsonl"));
            let git = crate::mnemo2::test_git::TestGit::fake();
            let root = tempfile::tempdir().expect("workspace");
            git.init(root.path(), "main", &[("README.md", "seed\n"), (".coding/backlog.jsonl", "")]);
            std::fs::write(root.path().join(".coding").join("backlog.jsonl"), "{\"id\":\"x\"}\n")
                .expect("dirty the backlog");
            require_clean_lead(git.as_git(), root.path(), "lead")
                .await
                .expect("a dirty backlog alone is allowed");
            // A stray temp file of an interrupted backlog write too.
            assert!(is_lead_bookkeeping(".coding/backlog.tmp"));
            std::fs::write(root.path().join(".coding").join("backlog.tmp"), "{}\n")
                .expect("a stray backlog temp file");
            require_clean_lead(git.as_git(), root.path(), "lead")
                .await
                .expect("a stray backlog.tmp is allowed");
            std::fs::write(root.path().join("README.md"), "changed\n").expect("dirty a source file");
            require_clean_lead(git.as_git(), root.path(), "lead")
                .await
                .expect_err("any other change still refuses");
        })
        .await;
    }

    /// Mnemo commits the lead's own bookkeeping before a merge or a dispatch,
    /// and only that: a dirty source file stays dirty and unstaged.
    #[tokio::test]
    async fn commit_lead_bookkeeping_commits_only_bookkeeping() {
        crate::mnemo2::test_budget::within_budget(
            "commit_lead_bookkeeping_commits_only_bookkeeping",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(
                    root.path(),
                    "wt/lead",
                    &[("README.md", "seed\n"), (".coding/plans/p.md", "# plan\n")],
                );
                std::fs::write(
                    root.path().join(".coding").join("plans").join("p.md"),
                    "# plan\nledger line\n",
                )
                .expect("dirty the plan");
                std::fs::write(root.path().join("README.md"), "changed by the lead\n")
                    .expect("dirty a source file");

                let sha = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect("the bookkeeping commits")
                    .expect("a commit was made");
                assert_eq!(
                    git.as_git().subject(root.path(), &sha).await.expect("subject"),
                    LEAD_BOOKKEEPING_COMMIT
                );
                let status = git.status_text(root.path());
                assert!(
                    !status.contains(".coding/plans/p.md"),
                    "the plan is committed: {status}"
                );
                assert!(
                    status.contains("README.md"),
                    "the source file stays dirty: {status}"
                );
            },
        )
        .await;
    }

    /// A clean lead checkout gets no commit, and nothing else either.
    #[tokio::test]
    async fn commit_lead_bookkeeping_is_a_no_op_when_clean() {
        crate::mnemo2::test_budget::within_budget(
            "commit_lead_bookkeeping_is_a_no_op_when_clean",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(
                    root.path(),
                    "wt/lead",
                    &[("README.md", "seed\n"), (".coding/plans/p.md", "# plan\n")],
                );
                let before = git.tip(root.path());
                assert!(
                    commit_lead_bookkeeping(git.as_git(), root.path())
                        .await
                        .expect("a clean checkout")
                        .is_none(),
                    "nothing is committed when nothing is dirty"
                );
                assert_eq!(git.tip(root.path()), before);
                assert_eq!(git.status_text(root.path()).trim(), "");
            },
        )
        .await;
    }

    /// A source file the lead has staged stays out of the bookkeeping commit
    /// and stays staged as it was, also when it is staged and edited again.
    #[tokio::test]
    async fn a_staged_source_file_stays_out_of_the_bookkeeping_commit() {
        crate::mnemo2::test_budget::within_budget(
            "a_staged_source_file_stays_out_of_the_bookkeeping_commit",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(
                    root.path(),
                    "wt/lead",
                    &[
                        ("src/lib.rs", "pub fn seed() {}\n"),
                        (".coding/plans/p.md", "# plan\n"),
                    ],
                );
                std::fs::write(
                    root.path().join("src").join("lib.rs"),
                    "pub fn changed() {}\n",
                )
                .expect("edit a source file");
                git.stage(root.path(), &["src/lib.rs"]);
                std::fs::write(
                    root.path().join(".coding").join("plans").join("p.md"),
                    "# plan\nledger line\n",
                )
                .expect("dirty the plan");
                let before = git.tip(root.path());

                let sha = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect("the bookkeeping commits")
                    .expect("a commit was made");
                let paths = git
                    .as_git()
                    .diff_names(root.path(), &before, &sha)
                    .await
                    .expect("diff names");
                assert_eq!(paths, vec![".coding/plans/p.md".to_string()]);
                let status = git.status_text(root.path());
                assert!(
                    status.contains("M  src/lib.rs"),
                    "the source stays staged: {status}"
                );

                std::fs::write(
                    root.path().join("src").join("lib.rs"),
                    "pub fn edited() {}\n",
                )
                .expect("edit the staged source file again");
                std::fs::write(
                    root.path().join(".coding").join("plans").join("p.md"),
                    "# plan\nledger line 2\n",
                )
                .expect("dirty the plan again");
                assert!(
                    commit_lead_bookkeeping(git.as_git(), root.path())
                        .await
                        .expect("the bookkeeping commits again")
                        .is_some(),
                    "another bookkeeping commit"
                );
                let status = git.status_text(root.path());
                assert!(
                    status.contains("MM src/lib.rs"),
                    "the source stays staged and edited: {status}"
                );
            },
        )
        .await;
    }

    /// A bookkeeping deletion that is already staged is committed by path,
    /// never staged again, and leaves the status clean.
    #[tokio::test]
    async fn a_staged_bookkeeping_deletion_is_committed() {
        crate::mnemo2::test_budget::within_budget(
            "a_staged_bookkeeping_deletion_is_committed",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(
                    root.path(),
                    "wt/lead",
                    &[
                        ("README.md", "seed\n"),
                        (".coding/plans/old.md", "# old\n"),
                    ],
                );
                let before = git.tip(root.path());
                std::fs::remove_file(root.path().join(".coding").join("plans").join("old.md"))
                    .expect("delete the plan");
                git.stage(root.path(), &[".coding/plans/old.md"]);
                let status = git.status_text(root.path());
                assert!(
                    status.contains("D  .coding/plans/old.md"),
                    "the deletion is staged: {status}"
                );

                let stage_calls = git.as_fake().calls_to("stage").len();
                let sha = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect("a staged deletion commits")
                    .expect("a commit was made");
                let paths = git
                    .as_git()
                    .diff_names(root.path(), &before, &sha)
                    .await
                    .expect("diff names");
                assert_eq!(paths, vec![".coding/plans/old.md".to_string()]);
                assert_eq!(
                    git.as_fake().calls_to("stage").len(),
                    stage_calls,
                    "the already staged deletion is never passed to git add"
                );
                assert_eq!(git.status_text(root.path()).trim(), "");
            },
        )
        .await;
    }

    /// A staged deletion, an unstaged deletion, a modified and an untracked
    /// bookkeeping file all land in one bookkeeping commit.
    #[tokio::test]
    async fn a_staged_deletion_and_other_bookkeeping_land_in_one_commit() {
        crate::mnemo2::test_budget::within_budget(
            "a_staged_deletion_and_other_bookkeeping_land_in_one_commit",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(
                    root.path(),
                    "wt/lead",
                    &[
                        ("README.md", "seed\n"),
                        (".coding/plans/staged-old.md", "# staged old\n"),
                        (".coding/plans/worktree-old.md", "# worktree old\n"),
                        (".coding/plans/edited.md", "# edited\n"),
                    ],
                );
                let before = git.tip(root.path());
                std::fs::remove_file(
                    root.path().join(".coding").join("plans").join("staged-old.md"),
                )
                .expect("delete the staged deletion");
                git.stage(root.path(), &[".coding/plans/staged-old.md"]);
                std::fs::remove_file(
                    root.path()
                        .join(".coding")
                        .join("plans")
                        .join("worktree-old.md"),
                )
                .expect("delete the unstaged deletion");
                std::fs::write(
                    root.path().join(".coding").join("plans").join("edited.md"),
                    "# edited\nline\n",
                )
                .expect("edit the plan");
                std::fs::write(
                    root.path().join(".coding").join("plans").join("new.md"),
                    "# new\n",
                )
                .expect("add an untracked plan");

                let sha = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect("the bookkeeping commits")
                    .expect("one commit");
                let mut paths = git
                    .as_git()
                    .diff_names(root.path(), &before, &sha)
                    .await
                    .expect("diff names");
                paths.sort();
                let mut expected = vec![
                    ".coding/plans/edited.md".to_string(),
                    ".coding/plans/new.md".to_string(),
                    ".coding/plans/staged-old.md".to_string(),
                    ".coding/plans/worktree-old.md".to_string(),
                ];
                expected.sort();
                assert_eq!(paths, expected);
                assert_eq!(git.status_text(root.path()).trim(), "");
            },
        )
        .await;
    }

    /// A bookkeeping file staged as new and then deleted from disk (`AD`) is
    /// dropped from the index by the staging and leaves nothing to commit.
    #[tokio::test]
    async fn a_staged_new_file_that_is_gone_leaves_nothing_to_commit() {
        crate::mnemo2::test_budget::within_budget(
            "a_staged_new_file_that_is_gone_leaves_nothing_to_commit",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(root.path(), "wt/lead", &[("README.md", "seed\n")]);
                let plans = root.path().join(".coding").join("plans");
                std::fs::create_dir_all(&plans).expect("create the plans folder");
                std::fs::write(plans.join("draft.md"), "# draft\n").expect("write the draft");
                git.stage(root.path(), &[".coding/plans/draft.md"]);
                std::fs::remove_file(plans.join("draft.md")).expect("delete the staged draft");
                let status = git.status_text(root.path());
                assert!(
                    status.contains("AD .coding/plans/draft.md"),
                    "the new file is staged and gone: {status}"
                );

                let before = git.tip(root.path());
                let result = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect("nothing to commit is not an error");
                assert!(result.is_none(), "nothing is committed");
                assert_eq!(git.tip(root.path()), before, "HEAD does not move");
                assert_eq!(git.status_text(root.path()).trim(), "");
            },
        )
        .await;
    }

    /// A bookkeeping file removed from the index but kept on disk and ignored
    /// (`git rm --cached` on an ignored file) is left out of the commit and
    /// stays a staged deletion.
    #[tokio::test]
    async fn an_untracked_but_kept_bookkeeping_file_is_left_alone() {
        crate::mnemo2::test_budget::within_budget(
            "an_untracked_but_kept_bookkeeping_file_is_left_alone",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(
                    root.path(),
                    "wt/lead",
                    &[
                        ("README.md", "seed\n"),
                        (".coding/plans/board.json", "{}\n"),
                    ],
                );
                git.write_exclude(root.path(), ".coding/plans/board.json\n");
                let board = root.path().join(".coding").join("plans").join("board.json");
                std::fs::remove_file(&board).expect("delete the board");
                git.stage(root.path(), &[".coding/plans/board.json"]);
                std::fs::write(&board, "{}\n").expect("put the ignored board back");
                let status = git.status_text(root.path());
                assert!(
                    status.contains("D  .coding/plans/board.json"),
                    "the deletion is staged with the file on disk: {status}"
                );

                let before = git.tip(root.path());
                let stage_calls = git.as_fake().calls_to("stage").len();
                let result = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect("the kept file is not an error");
                assert!(result.is_none(), "the kept file is never put back");
                assert_eq!(git.tip(root.path()), before, "HEAD does not move");
                assert_eq!(
                    git.as_fake().calls_to("stage").len(),
                    stage_calls,
                    "nothing is staged"
                );
                let status = git.status_text(root.path());
                assert!(
                    status.contains("D  .coding/plans/board.json"),
                    "the deletion stays staged: {status}"
                );
            },
        )
        .await;
    }

    /// A temp file staged by accident stays staged and out of the commit,
    /// while a staged deletion of a committed temp file is committed.
    #[tokio::test]
    async fn a_staged_temp_file_stays_out_of_the_bookkeeping_commit() {
        crate::mnemo2::test_budget::within_budget(
            "a_staged_temp_file_stays_out_of_the_bookkeeping_commit",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(
                    root.path(),
                    "wt/lead",
                    &[
                        ("README.md", "seed\n"),
                        (".coding/plans/p.md", "# plan\n"),
                        (".coding/plans/committed.tmp", "old temp\n"),
                    ],
                );
                let before = git.tip(root.path());
                std::fs::write(
                    root.path().join(".coding").join("plans").join("board.json.tmp"),
                    "{\"half\":",
                )
                .expect("stage a stray temp file");
                git.stage(root.path(), &[".coding/plans/board.json.tmp"]);
                std::fs::write(
                    root.path().join(".coding").join("plans").join("p.md"),
                    "# plan\nledger\n",
                )
                .expect("dirty the plan");

                let sha = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect("the bookkeeping commits")
                    .expect("a commit was made");
                let paths = git
                    .as_git()
                    .diff_names(root.path(), &before, &sha)
                    .await
                    .expect("diff names");
                assert_eq!(paths, vec![".coding/plans/p.md".to_string()]);
                let status = git.status_text(root.path());
                assert!(
                    status.contains("A  .coding/plans/board.json.tmp"),
                    "the stray temp file stays staged: {status}"
                );

                std::fs::remove_file(
                    root.path()
                        .join(".coding")
                        .join("plans")
                        .join("committed.tmp"),
                )
                .expect("delete the committed temp file");
                git.stage(root.path(), &[".coding/plans/committed.tmp"]);
                let moved_before = git.tip(root.path());
                let sha = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect("the staged deletion commits")
                    .expect("a commit was made");
                let paths = git
                    .as_git()
                    .diff_names(root.path(), &moved_before, &sha)
                    .await
                    .expect("diff names");
                assert_eq!(paths, vec![".coding/plans/committed.tmp".to_string()]);
                let status = git.status_text(root.path());
                assert!(
                    status.contains("A  .coding/plans/board.json.tmp"),
                    "the stray temp file still stays staged: {status}"
                );
                assert!(
                    !status.contains("committed.tmp"),
                    "the deletion is committed: {status}"
                );
            },
        )
        .await;
    }

    /// A merge in progress refuses before anything is staged, because git
    /// cannot commit by path during a merge.
    #[tokio::test]
    async fn a_merge_in_progress_refuses_before_staging() {
        crate::mnemo2::test_budget::within_budget(
            "a_merge_in_progress_refuses_before_staging",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(
                    root.path(),
                    "wt/lead",
                    &[
                        ("README.md", "seed\n"),
                        ("shared.txt", "base\n"),
                        (".coding/plans/p.md", "# plan\n"),
                    ],
                );
                git.create_branch(root.path(), "other");
                git.checkout_branch(root.path(), "other");
                git.commit_files(root.path(), "other side", &[("shared.txt", "other\n")]);
                git.checkout_branch(root.path(), "wt/lead");
                git.commit_files(root.path(), "lead side", &[("shared.txt", "lead\n")]);
                let outcome = git
                    .as_git()
                    .merge_no_ff(root.path(), "other", "merge other")
                    .await
                    .expect("the merge runs");
                assert!(
                    matches!(outcome, mnemo::project::git_seam::MergeOutcome::Conflict { .. }),
                    "the merge conflicts: {outcome:?}"
                );
                std::fs::write(
                    root.path().join(".coding").join("plans").join("p.md"),
                    "# plan\ndirty\n",
                )
                .expect("dirty the plan");
                let stage_calls = git.as_fake().calls_to("stage").len();

                let error = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect_err("the merge refuses the commit");
                assert_eq!(
                    error,
                    "a merge is in progress in the lead checkout; finish it or run git merge --abort, then retry"
                );
                assert_eq!(
                    git.as_fake().calls_to("stage").len(),
                    stage_calls,
                    "nothing is staged"
                );
                assert!(
                    git.as_git()
                        .merge_in_progress(root.path())
                        .await
                        .expect("the merge check runs"),
                    "the merge is still in progress"
                );
            },
        )
        .await;
    }

    /// Hand-made status entries for renames: a rename inside the bookkeeping
    /// names both paths, unless its source is still on disk (a case-only
    /// rename on a case-insensitive file system, or a really different name),
    /// a rename across the bookkeeping boundary stays out, and a rename whose
    /// bookkeeping side the caller just staged names that path alone.
    #[test]
    fn bookkeeping_paths_to_commit_handles_renames() {
        let entry = |code: &str, path: &str, orig: Option<&str>| StatusEntry {
            code: code.to_string(),
            path: path.to_string(),
            orig_path: orig.map(str::to_string),
        };
        let no_files = |_: &str| false;

        let inside = [entry(
            "R ",
            ".coding/plans/new.md",
            Some(".coding/plans/old.md"),
        )];
        assert_eq!(
            bookkeeping_paths_to_commit(&inside, &[], no_files),
            vec![
                ".coding/plans/new.md".to_string(),
                ".coding/plans/old.md".to_string(),
            ]
        );

        let across = [entry(
            "R ",
            ".coding/knowledge/notes.md",
            Some("docs/notes.md"),
        )];
        assert!(
            bookkeeping_paths_to_commit(&across, &[], no_files).is_empty(),
            "a cross-boundary rename stays out"
        );

        let just_staged = [".coding/knowledge/notes.md".to_string()];
        assert_eq!(
            bookkeeping_paths_to_commit(&across, &just_staged, no_files),
            vec![".coding/knowledge/notes.md".to_string()]
        );

        let case_only = [entry(
            "R ",
            ".coding/plans/plan.md",
            Some(".coding/plans/Plan.md"),
        )];
        let case_source_on_disk = |path: &str| path == ".coding/plans/Plan.md";
        assert!(
            bookkeeping_paths_to_commit(&case_only, &[], case_source_on_disk).is_empty(),
            "a case-only rename whose source still resolves is skipped"
        );
        assert_eq!(
            bookkeeping_paths_to_commit(&case_only, &[], no_files),
            vec![
                ".coding/plans/plan.md".to_string(),
                ".coding/plans/Plan.md".to_string(),
            ],
            "on a case-sensitive file system both paths are committed"
        );

        let source_on_disk = |path: &str| path == ".coding/plans/old.md";
        assert_eq!(
            bookkeeping_paths_to_commit(&inside, &[], source_on_disk),
            vec![".coding/plans/new.md".to_string()],
            "a rename whose source is still on disk takes only the new path"
        );
    }

    /// On real git (`git status` reports renames): a staged rename between
    /// two plan files, a staged deletion, an edited plan and a staged source
    /// file end in one bookkeeping commit, and the source stays staged.
    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_real_git_bookkeeping_commit_takes_renames_and_leaves_staged_sources() {
        crate::mnemo2::test_budget::within_budget(
            "a_real_git_bookkeeping_commit_takes_renames_and_leaves_staged_sources",
            async move {
                let git = crate::mnemo2::test_git::TestGit::Real;
                let root = tempfile::tempdir().expect("workspace");
                git.init(
                    root.path(),
                    "wt/lead",
                    &[
                        ("README.md", "seed\n"),
                        ("src/lib.rs", "pub fn seed() {}\n"),
                        (".coding/plans/stay.md", "# stay\n"),
                        (".coding/plans/move.md", "# moved\n"),
                        (".coding/plans/edited.md", "# edited\n"),
                    ],
                );
                let before = git.tip(root.path());
                let plans = root.path().join(".coding").join("plans");
                std::fs::remove_file(plans.join("move.md")).expect("remove the plan's old name");
                std::fs::write(plans.join("moved.md"), "# moved\n")
                    .expect("write the plan's new name");
                git.stage(
                    root.path(),
                    &[".coding/plans/move.md", ".coding/plans/moved.md"],
                );
                std::fs::remove_file(plans.join("stay.md")).expect("delete the plan");
                git.stage(root.path(), &[".coding/plans/stay.md"]);
                std::fs::write(plans.join("edited.md"), "# edited\nline\n")
                    .expect("edit the plan");
                std::fs::write(
                    root.path().join("src").join("lib.rs"),
                    "pub fn changed() {}\n",
                )
                .expect("edit the source");
                git.stage(root.path(), &["src/lib.rs"]);

                let sha = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect("the bookkeeping commits")
                    .expect("a commit was made");
                let paths = git
                    .as_git()
                    .diff_names(root.path(), &before, &sha)
                    .await
                    .expect("diff names");
                for expected in [
                    ".coding/plans/edited.md",
                    ".coding/plans/moved.md",
                    ".coding/plans/stay.md",
                ] {
                    assert!(
                        paths.iter().any(|path| path == expected),
                        "the commit holds {expected}: {paths:?}"
                    );
                }
                assert!(
                    !paths.iter().any(|path| path == "src/lib.rs")
                        && !paths.iter().any(|path| path == "README.md"),
                    "the commit holds no source file: {paths:?}"
                );
                let status = git.status_text(root.path());
                assert!(
                    status.contains("M  src/lib.rs"),
                    "the source stays staged: {status}"
                );
                assert!(
                    !status.contains(".coding/"),
                    "no bookkeeping stays dirty: {status}"
                );
            },
        )
        .await;
    }

    /// A bookkeeping path that vanishes between the status read and `git add`
    /// (a background writer renaming its temp file away) must not fail the
    /// commit: the rest of the bookkeeping lands.
    #[tokio::test]
    async fn a_vanished_bookkeeping_path_does_not_fail_the_commit() {
        crate::mnemo2::test_budget::within_budget(
            "a_vanished_bookkeeping_path_does_not_fail_the_commit",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(
                    root.path(),
                    "wt/lead",
                    &[("README.md", "seed\n"), (".coding/plans/p.md", "# plan\n")],
                );
                let before = git.tip(root.path());
                std::fs::write(
                    root.path().join(".coding").join("plans").join("p.md"),
                    "# plan\nledger line\n",
                )
                .expect("dirty the plan");
                std::fs::create_dir_all(root.path().join(".coding").join("reviews"))
                    .expect("create the reviews folder");
                std::fs::write(
                    root.path().join(".coding").join("reviews").join("draft.md"),
                    "# draft\n",
                )
                .expect("write an untracked bookkeeping file");
                git.as_fake().remove_files_before(
                    "stage",
                    1,
                    root.path(),
                    &[".coding/reviews/draft.md"],
                );

                let sha = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect("a vanished bookkeeping path does not fail the commit")
                    .expect("a commit was made");
                let paths = git
                    .as_git()
                    .diff_names(root.path(), &before, &sha)
                    .await
                    .expect("diff names");
                assert_eq!(paths, vec![".coding/plans/p.md".to_string()]);
                assert_eq!(git.as_fake().calls_to("stage").len(), 2);
                assert_eq!(git.status_text(root.path()).trim(), "");
            },
        )
        .await;
    }

    /// When the only bookkeeping path vanishes before it is staged there is
    /// nothing left to commit: no empty stage, no commit, and a dirty source
    /// file stays unstaged.
    #[tokio::test]
    async fn a_bookkeeping_commit_with_nothing_left_is_skipped() {
        crate::mnemo2::test_budget::within_budget(
            "a_bookkeeping_commit_with_nothing_left_is_skipped",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(root.path(), "wt/lead", &[("README.md", "seed\n")]);
                let before = git.tip(root.path());
                std::fs::write(root.path().join("README.md"), "changed by the lead\n")
                    .expect("dirty a source file");
                std::fs::create_dir_all(root.path().join(".coding").join("reviews"))
                    .expect("create the reviews folder");
                std::fs::write(
                    root.path().join(".coding").join("reviews").join("draft.md"),
                    "# draft\n",
                )
                .expect("write an untracked bookkeeping file");
                git.as_fake().remove_files_before(
                    "stage",
                    1,
                    root.path(),
                    &[".coding/reviews/draft.md"],
                );

                assert!(
                    commit_lead_bookkeeping(git.as_git(), root.path())
                        .await
                        .expect("nothing left to commit")
                        .is_none(),
                    "no bookkeeping is left to commit"
                );
                assert_eq!(git.tip(root.path()), before);
                assert_eq!(git.as_fake().calls_to("stage").len(), 1);
                assert_eq!(git.status_text(root.path()).trim_end(), " M README.md");
            },
        )
        .await;
    }

    /// The temp files of atomic writes are never part of the bookkeeping
    /// commit, and a second call with only those temp files dirty is a no-op
    /// that never calls `stage`.
    #[tokio::test]
    async fn atomic_write_temp_files_stay_out_of_the_bookkeeping_commit() {
        crate::mnemo2::test_budget::within_budget(
            "atomic_write_temp_files_stay_out_of_the_bookkeeping_commit",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(
                    root.path(),
                    "wt/lead",
                    &[("README.md", "seed\n"), (".coding/plans/p.md", "# plan\n")],
                );
                let before = git.tip(root.path());
                std::fs::write(
                    root.path().join(".coding").join("plans").join("p.md"),
                    "# plan\nledger line\n",
                )
                .expect("dirty the plan");
                let temps = [
                    ".coding/plans/board.json.tmp",
                    ".coding/knowledge/INDEX.md.tmp",
                    ".coding/laya/dispatch_routing.jsonl.tmp",
                    ".coding/backlog.tmp",
                ];
                for path in temps {
                    let file = path
                        .split('/')
                        .fold(root.path().to_path_buf(), |dir, part| dir.join(part));
                    std::fs::create_dir_all(file.parent().expect("parent"))
                        .expect("create the temp folder");
                    std::fs::write(&file, "partial\n").expect("write a temp file");
                }

                let sha = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect("the bookkeeping commits")
                    .expect("a commit was made");
                let paths = git
                    .as_git()
                    .diff_names(root.path(), &before, &sha)
                    .await
                    .expect("diff names");
                assert_eq!(paths, vec![".coding/plans/p.md".to_string()]);
                let status = git.status_text(root.path());
                for path in temps {
                    assert!(
                        status.contains(&format!("?? {path}")),
                        "the temp file {path} stays untracked: {status}"
                    );
                }
                let stage_calls = git.as_fake().calls_to("stage").len();
                assert!(
                    commit_lead_bookkeeping(git.as_git(), root.path())
                        .await
                        .expect("only temp files are dirty")
                        .is_none(),
                    "temp files alone make no bookkeeping commit"
                );
                assert_eq!(git.as_fake().calls_to("stage").len(), stage_calls);
            },
        )
        .await;
    }

    /// A temp file committed by accident is left out while it exists, but its
    /// deletion is committed once it is gone from disk.
    #[tokio::test]
    async fn a_committed_temp_file_that_is_gone_is_removed() {
        crate::mnemo2::test_budget::within_budget(
            "a_committed_temp_file_that_is_gone_is_removed",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(
                    root.path(),
                    "wt/lead",
                    &[
                        ("README.md", "seed\n"),
                        (".coding/plans/board.json.tmp", "{}\n"),
                    ],
                );
                let before = git.tip(root.path());
                let temp = root
                    .path()
                    .join(".coding")
                    .join("plans")
                    .join("board.json.tmp");
                std::fs::write(&temp, "{\"a\":1}\n").expect("modify the committed temp file");
                assert!(
                    commit_lead_bookkeeping(git.as_git(), root.path())
                        .await
                        .expect("a modified temp file is no bookkeeping to commit")
                        .is_none(),
                    "a temp file still on disk is left out"
                );
                assert_eq!(git.tip(root.path()), before);
                assert!(git.as_fake().calls_to("stage").is_empty());

                std::fs::remove_file(&temp).expect("delete the temp file");
                let sha = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect("the deletion commits")
                    .expect("a commit was made");
                let paths = git
                    .as_git()
                    .diff_names(root.path(), &before, &sha)
                    .await
                    .expect("diff names");
                assert_eq!(paths, vec![".coding/plans/board.json.tmp".to_string()]);
                assert_eq!(git.status_text(root.path()).trim(), "");
            },
        )
        .await;
    }

    /// A stage error with every listed path still present is Git's own
    /// message, returned unchanged after one attempt.
    #[tokio::test]
    async fn other_stage_errors_surface_unchanged() {
        crate::mnemo2::test_budget::within_budget("other_stage_errors_surface_unchanged", async move {
            let git = crate::mnemo2::test_git::TestGit::fake();
            let root = tempfile::tempdir().expect("workspace");
            git.init(
                root.path(),
                "wt/lead",
                &[("README.md", "seed\n"), (".coding/plans/p.md", "# plan\n")],
            );
            let before = git.tip(root.path());
            std::fs::write(
                root.path().join(".coding").join("plans").join("p.md"),
                "# plan\nledger line\n",
            )
            .expect("dirty the plan");
            let error = mnemo::project::git_seam::GitError::Failed {
                args: vec![
                    "add".to_string(),
                    "--".to_string(),
                    ".coding/plans/p.md".to_string(),
                ],
                code: Some(128),
                stderr: "fatal: Unable to create '.git/index.lock': File exists.\n"
                    .to_string(),
                stdout: String::new(),
            };
            git.as_fake().fail_next("stage", root.path(), error.clone());

            let refused = commit_lead_bookkeeping(git.as_git(), root.path())
                .await
                .expect_err("any other git error refuses the commit");
            assert_eq!(refused, error.to_string());
            assert_eq!(git.as_fake().calls_to("stage").len(), 1);
            assert_eq!(git.tip(root.path()), before);
        })
        .await;
    }

    /// Bookkeeping paths that keep vanishing earn at most three stage calls;
    /// the third failure is reported without another status read.
    #[tokio::test]
    async fn bookkeeping_paths_that_keep_vanishing_stop_after_three_attempts() {
        crate::mnemo2::test_budget::within_budget(
            "bookkeeping_paths_that_keep_vanishing_stop_after_three_attempts",
            async move {
                let git = crate::mnemo2::test_git::TestGit::fake();
                let root = tempfile::tempdir().expect("workspace");
                git.init(
                    root.path(),
                    "wt/lead",
                    &[("README.md", "seed\n"), (".coding/plans/p.md", "# plan\n")],
                );
                let before = git.tip(root.path());
                std::fs::write(
                    root.path().join(".coding").join("plans").join("p.md"),
                    "# plan\nledger line\n",
                )
                .expect("dirty the plan");
                let drafts = [
                    ".coding/reviews/draft1.md",
                    ".coding/reviews/draft2.md",
                    ".coding/reviews/draft3.md",
                    ".coding/reviews/draft4.md",
                ];
                for path in drafts {
                    let file = path
                        .split('/')
                        .fold(root.path().to_path_buf(), |dir, part| dir.join(part));
                    std::fs::create_dir_all(file.parent().expect("parent"))
                        .expect("create the reviews folder");
                    std::fs::write(&file, "# draft\n").expect("write a draft");
                }
                for (index, path) in drafts.iter().take(3).enumerate() {
                    git.as_fake()
                        .remove_files_before("stage", index + 1, root.path(), &[*path]);
                }

                let refused = commit_lead_bookkeeping(git.as_git(), root.path())
                    .await
                    .expect_err("the third failure is reported");
                assert!(
                    refused.contains(".coding/reviews/draft3.md"),
                    "the error names the third vanished path: {refused}"
                );
                assert_eq!(git.as_fake().calls_to("stage").len(), 3);
                assert_eq!(git.tip(root.path()), before);
                let status = git.status_text(root.path());
                for line in status.lines() {
                    assert!(
                        line.starts_with(" M") || line.starts_with("??"),
                        "nothing is staged: {line}"
                    );
                }
                assert!(status.contains(" M .coding/plans/p.md"), "{status}");
            },
        )
        .await;
    }
}
