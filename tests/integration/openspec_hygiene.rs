// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! OpenSpec hygiene enforced end to end (plan 95b64c9b, step 11).
//!
//! Five outcomes of the hygiene work, proven through the plan board and the
//! **real** git seam — `CliGit` behind `GitSpecCommitter` — in a throwaway
//! repository with one initial commit:
//!
//! 1. a step naming a file no capability owns is warned about, and refused
//!    under `strict_ownership`;
//! 2. a close leaves exactly one `spec: close plan …` commit holding the
//!    changed `spec.md` and its archive folder, and the spec carries a
//!    spec-level `## History` line for the plan;
//! 3. a stale "Monsters are not built yet." Purpose blocks the close until a
//!    Purpose `spec_edit` removes it, after which the finding can be marked
//!    fixed;
//! 4. a requirement revised twice inside one plan keeps both rejected versions
//!    and gets exactly one History line, marked "(revised during plan)";
//! 5. a closed plan that never touched its capability's spec can be backfilled
//!    afterwards, and the hygiene report stops owing it.
//!
//! Nothing here is `#[ignore]`d: the other integration suites already shell out
//! to `git init` in a tempdir (tests/integration/headless.rs), and each test
//! runs one or two closes, well inside the per-test budget.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;

use mnemo::app::openspec::commit::GitSpecCommitter;
use mnemo::app::openspec::SpecEdit;
use mnemo::app::plan_board::{CloseOutcome, FindingStatus, PlanBoard, PlanDraft, PlanEdit};
use mnemo::app::team_ledger::{OpenTask, PlanReview, TeamLedger};
use mnemo::app::tool::workflow::board::PlanCreateTool;
use mnemo::openspec::{Delta, Requirement, Scenario};
use mnemo::project::git_seam::cli_git;
use mnemo::tool::Tool;

// ── fixtures ──────────────────────────────────────────────────────────────

/// The governed files of the `monsters` capability: a directory glob, so the
/// spec-impact gate covers every creature file, not one hand-listed path.
const GOVERNED_CONFIG: &str = "governed_files:\n  monsters:\n    - crates/fg_sim/src/world/creatures/**\n";

/// The one source file the plans below touch, owned by `monsters` through the
/// glob in [`GOVERNED_CONFIG`].
const DENS: &str = "crates/fg_sim/src/world/creatures/dens.rs";

/// A canonical capability spec with one requirement and one scenario each.
fn monsters_spec(purpose: &str) -> String {
    format!(
        "# monsters\n\n\
         ## Purpose\n{purpose}\n\n\
         ## Requirements\n\n\
         ### Requirement: Dens spawn\n\n\
         The system SHALL place one den in every region.\n\n\
         #### Scenario: A den exists\n\
         - **WHEN** a world is generated\n\
         - **THEN** a den exists in every region\n"
    )
}

/// Write a file, creating its parent folders.
fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Read a file as text.
fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// Run `git` in `dir`, asserting success, and return its trimmed stdout with
/// Windows line endings normalised.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("cannot run git {args:?}: {e}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .replace("\r\n", "\n")
        .trim_end()
        .to_string()
}

/// Commit everything with a fixed committer date, so a test can place a spec's
/// first commit after a plan's close without waiting for the clock.
fn commit_at(dir: &Path, message: &str, stamp: &str) {
    let output = Command::new("git")
        .current_dir(dir)
        .args(["commit", "-q", "-m", message])
        .env("GIT_AUTHOR_DATE", stamp)
        .env("GIT_COMMITTER_DATE", stamp)
        .output()
        .unwrap_or_else(|e| panic!("cannot run git commit: {e}"));
    assert!(
        output.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A throwaway repository with a local git identity, the OpenSpec config, one
/// capability spec and the creature source file, all in one initial commit.
fn init_repo(dir: &Path, config: &str, spec: &str) {
    git(dir, &["init", "-q"]);
    git(dir, &["config", "user.name", "Mnemo Test"]);
    git(dir, &["config", "user.email", "mnemo@example.test"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    write(&dir.join(".coding/openspec/config.yaml"), config);
    write(
        &dir.join(".coding/openspec/specs/monsters/spec.md"),
        spec,
    );
    write(&dir.join(DENS), "// Dens decide where monsters spawn.\n");
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "initial"]);
}

/// A board over `<repo>/.coding/plans` whose close commits through the real
/// `CliGit`, so the repository root is `<repo>` as in a checkout.
fn repo_board(dir: &Path) -> PlanBoard {
    PlanBoard::new(
        dir.join(".coding").join("plans"),
        dir.join(".coding").join("reviews"),
    )
    .with_committer(Arc::new(GitSpecCommitter(cli_git())))
}

/// The one step the plans below carry: it names the creature file, so the
/// spec-impact gate and the ownership lint both have something to look at.
fn dens_step() -> String {
    format!(
        "**Dens** — make dens follow the noise field: edit {DENS} and dens_test.rs, then run \
         cargo test. Done when the dens test names {DENS}."
    )
}

/// A draft that clears the resumability gate (context length, step text).
fn draft(title: &str, steps: Vec<String>) -> PlanDraft {
    PlanDraft {
        title: title.to_string(),
        goal: "Keep the monsters capability in step with the code that changes it.".to_string(),
        context: format!(
            "Why: monster behaviour shipped without a spec ({DENS}). Constraint: keep the save \
             format. Verify: cargo test."
        ),
        steps,
        ..PlanDraft::default()
    }
}

/// An ADDED requirement delta with the `why` and `change` a delta needs.
fn added(capability: &str, name: &str, text: &str, change: &str) -> Delta {
    let mut requirement = Requirement::new(
        name,
        text,
        vec![Scenario::new(
            "It holds",
            vec!["the world loads".to_string()],
            vec!["it holds".to_string()],
            Vec::new(),
        )],
    );
    requirement.why = "The rule exists because the code shipped without a spec at all, and \
                       the old spec could not say what the behaviour was."
        .to_string();
    requirement.change = change.to_string();
    let mut delta = Delta {
        capability: capability.to_string(),
        ..Delta::default()
    };
    delta.added.push(requirement);
    delta
}

/// A MODIFIED requirement delta: the plan replaces a rule it changed before.
fn modified(
    capability: &str,
    name: &str,
    text: &str,
    change: &str,
    revised_because: &str,
) -> Delta {
    let mut requirement = Requirement::new(
        name,
        text,
        vec![Scenario::new(
            "It holds",
            vec!["the world loads".to_string()],
            vec!["it holds".to_string()],
            Vec::new(),
        )],
    );
    requirement.why = "The rule exists because the code shipped without a spec at all, and \
                       the old spec could not say what the behaviour was."
        .to_string();
    requirement.change = change.to_string();
    requirement.revised_because = revised_because.to_string();
    let mut delta = Delta {
        capability: capability.to_string(),
        ..Delta::default()
    };
    delta.modified.push(requirement);
    delta
}

/// Tick every step of a plan done, so a close reaches its gates.
fn complete_steps(board: &PlanBoard, id: &str) {
    let count = board.get(id).unwrap().steps.len();
    for index in 0..count {
        board.tick(id, index, "done").unwrap();
    }
}

/// The text of one `### Requirement:` block, up to the next level-three or
/// level-two heading.
fn requirement_block<'a>(spec: &'a str, name: &str) -> &'a str {
    let marker = format!("### Requirement: {name}");
    let start = spec
        .find(&marker)
        .unwrap_or_else(|| panic!("no requirement '{name}' in:\n{spec}"));
    let rest = &spec[start + marker.len()..];
    let end = rest
        .match_indices("\n### ")
        .map(|(at, _)| at)
        .chain(rest.match_indices("\n## ").map(|(at, _)| at))
        .min()
        .unwrap_or(rest.len());
    rest[..end].trim_end()
}

/// The bullet lines of one requirement's `**History:**` block.
fn requirement_history(block: &str) -> Vec<&str> {
    let Some(start) = block.find("**History:**") else {
        return Vec::new();
    };
    block[start..]
        .lines()
        .skip(1)
        .take_while(|line| line.trim_start().starts_with("- "))
        .collect()
}

/// The body of a `## <title>` section, up to the next level-two heading.
fn section<'a>(spec: &'a str, title: &str) -> &'a str {
    let marker = format!("## {title}");
    let start = spec
        .find(&marker)
        .unwrap_or_else(|| panic!("no section '{title}' in:\n{spec}"));
    let rest = &spec[start + marker.len()..];
    let end = rest
        .match_indices("\n## ")
        .map(|(at, _)| at)
        .next()
        .unwrap_or(rest.len());
    rest[..end].trim()
}

/// A ledger whose team review passes and whose merges are `merges`.
struct PassingLedger {
    merges: Vec<String>,
}

impl PassingLedger {
    fn new() -> Self {
        Self { merges: Vec::new() }
    }

    fn with_merges(merges: &[&str]) -> Self {
        Self {
            merges: merges.iter().map(|sha| sha.to_string()).collect(),
        }
    }
}

#[async_trait]
impl TeamLedger for PassingLedger {
    async fn live_worker_turns(&self) -> usize {
        0
    }

    async fn open_tasks(&self, _plan_id: &str, _step_index: Option<usize>) -> Vec<OpenTask> {
        Vec::new()
    }

    async fn plan_review(&self, _plan_id: &str, _plan_title: &str) -> PlanReview {
        PlanReview::Ready {
            report: "## Verdict: PASS\n\nEvery worker task merged; no finding is open.\n"
                .to_string(),
        }
    }

    async fn merge_commits(&self, _plan_id: &str) -> Vec<String> {
        self.merges.clone()
    }
}

// ── 1. ownership lint ─────────────────────────────────────────────────────

#[tokio::test]
async fn unowned_step_file_is_flagged() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join(".coding/openspec/config.yaml");
    // A source root with no capability owning dens.rs: the lint must find it.
    write(&config, "source_roots:\n  - crates/*/src\n");
    let board = Arc::new(PlanBoard::new(
        dir.path().join(".coding/plans"),
        dir.path().join(".coding/reviews"),
    ));
    let created = PlanCreateTool::new(board.clone())
        .execute(json!({
            "title": "Dens follow the noise field",
            "goal": "Spawn dens where the noise field peaks, not on a fixed grid.",
            "context": format!(
                "Why: dens sit on a fixed grid ({DENS}). Constraint: keep the save format. \
                 Verify: cargo test."
            ),
            "steps": [dens_step()],
        }))
        .await;
    assert!(created.success, "{}", created.output);
    assert!(
        created
            .output
            .contains(&format!("Ownership warning: {DENS} is owned by no capability")),
        "plan_create must warn about the unowned file:\n{}",
        created.output
    );

    // The same plan under strict ownership is refused, naming the file.
    write(
        &config,
        "strict_ownership: true\nsource_roots:\n  - crates/*/src\n",
    );
    let refused = PlanCreateTool::new(board)
        .execute(json!({
            "title": "Dens follow the noise field",
            "goal": "Spawn dens where the noise field peaks, not on a fixed grid.",
            "context": format!(
                "Why: dens sit on a fixed grid ({DENS}). Constraint: keep the save format. \
                 Verify: cargo test."
            ),
            "steps": [dens_step()],
        }))
        .await;
    assert!(!refused.success, "{}", refused.output);
    assert!(
        refused.output.contains("ownership:") && refused.output.contains(DENS),
        "the refusal comes from the ownership gate and names the file:\n{}",
        refused.output
    );
    assert!(
        refused.output.contains("governed_files") && refused.output.contains("ungoverned"),
        "the refusal names both remedies:\n{}",
        refused.output
    );
}

// ── 2. the close commits its spec merge ───────────────────────────────────

#[tokio::test]
async fn close_produces_exactly_one_spec_commit_with_history() {
    let dir = tempfile::tempdir().unwrap();
    init_repo(
        dir.path(),
        GOVERNED_CONFIG,
        &monsters_spec("Monsters roam the world and defend their dens."),
    );
    let board = repo_board(dir.path());
    let plan = board
        .create(PlanDraft {
            spec_deltas: vec![added(
                "monsters",
                "Turret aggro",
                "The system SHALL target the nearest turret first.",
                "added 'Turret aggro'",
            )],
            ..draft("Monsters defend their dens", vec![dens_step()])
        })
        .unwrap();
    complete_steps(&board, &plan.id);

    let before: usize = git(dir.path(), &["rev-list", "--count", "HEAD"])
        .parse()
        .expect("a commit count");
    let outcome = board.try_close(&plan.id, &PassingLedger::new()).await;
    let CloseOutcome::Closed {
        spec_changes,
        spec_commit,
        ..
    } = outcome
    else {
        panic!("expected a closed plan, got {outcome:?}");
    };
    assert!(!spec_changes.is_empty(), "the close reports its spec changes");
    assert!(spec_commit.is_some(), "the close commits its spec merge");

    // Exactly one commit, and it is the spec merge.
    let after: usize = git(dir.path(), &["rev-list", "--count", "HEAD"])
        .parse()
        .expect("a commit count");
    assert_eq!(after, before + 1, "a close makes exactly one commit");
    let subject = git(dir.path(), &["log", "-1", "--format=%s"]);
    assert_eq!(
        subject,
        format!("spec: close plan {} {}", plan.id, plan.title),
        "the commit subject names the plan"
    );
    let files = git(dir.path(), &["show", "--name-only", "--format=", "HEAD"]);
    assert!(
        files
            .lines()
            .any(|line| line == ".coding/openspec/specs/monsters/spec.md"),
        "the commit holds the changed spec:\n{files}"
    );
    assert!(
        files
            .lines()
            .any(|line| line.contains(".coding/openspec/changes/archive/")),
        "the commit holds the archive folder:\n{files}"
    );

    // The touched spec ends with a History line for the plan.
    let spec = read(&dir.path().join(".coding/openspec/specs/monsters/spec.md"));
    let history = section(&spec, "History");
    assert!(
        history.contains(&format!("plan {}", plan.id)),
        "the spec-level History names the plan:\n{spec}"
    );
    assert!(
        spec.trim_end().ends_with(history),
        "History is the last section of spec.md:\n{spec}"
    );

    // Nothing under .coding/openspec is left for the lead to commit by hand.
    assert_eq!(
        git(dir.path(), &["status", "--porcelain", "--", ".coding/openspec"]),
        "",
        "the close leaves no spec file uncommitted"
    );
}

// ── 3. the close-time drift pass ──────────────────────────────────────────

#[tokio::test]
async fn stale_not_built_sentence_is_caught_at_close() {
    let dir = tempfile::tempdir().unwrap();
    init_repo(
        dir.path(),
        GOVERNED_CONFIG,
        &monsters_spec("Monsters are not built yet."),
    );
    let board = repo_board(dir.path());
    let plan = board
        .create(PlanDraft {
            spec_deltas: vec![added(
                "monsters",
                "Turret aggro",
                "The system SHALL target the nearest turret first.",
                "added 'Turret aggro'",
            )],
            ..draft("Monsters defend their dens", vec![dens_step()])
        })
        .unwrap();
    complete_steps(&board, &plan.id);

    let blocked = board.try_close(&plan.id, &PassingLedger::new()).await;
    let CloseOutcome::Blocked { reasons } = blocked else {
        panic!("the stale sentence must block the close, got {blocked:?}");
    };
    assert!(
        reasons
            .iter()
            .any(|reason| reason.contains("Monsters are not built yet.")),
        "the finding quotes the stale sentence:\n{reasons:#?}"
    );

    // The finding is recorded on the plan.
    let findings = board.get(&plan.id).unwrap().spec_findings;
    let finding = findings
        .iter()
        .find(|finding| finding.excerpt.contains("Monsters are not built yet."))
        .unwrap_or_else(|| panic!("no drift finding quoting the sentence: {findings:?}"))
        .clone();

    // "Fixed" is refused while the sentence is still in the merged spec.
    let too_early = board
        .resolve_spec_finding(&plan.id, &finding.id, FindingStatus::Fixed, "")
        .await;
    assert!(
        too_early.is_err(),
        "the sentence is still there, so 'fixed' must be refused: {too_early:?}"
    );

    // The plan carries the prose change; the old Purpose goes to the archive.
    board
        .update(
            &plan.id,
            PlanEdit {
                spec_edits: vec![SpecEdit {
                    capability: "monsters".to_string(),
                    section: "Purpose".to_string(),
                    text: "Monsters roam the world and defend their dens.".to_string(),
                    change: "drop 'not built yet'".to_string(),
                }],
                ..PlanEdit::default()
            },
        )
        .unwrap();

    // With the text gone, the same finding resolves and the plan closes.
    board
        .resolve_spec_finding(&plan.id, &finding.id, FindingStatus::Fixed, "")
        .await
        .unwrap_or_else(|e| panic!("the excerpt is gone, so 'fixed' must be accepted: {e}"));
    let closed = board.try_close(&plan.id, &PassingLedger::new()).await;
    assert!(
        matches!(closed, CloseOutcome::Closed { .. }),
        "after the Purpose edit the plan closes, got {closed:?}"
    );

    let spec = read(&dir.path().join(".coding/openspec/specs/monsters/spec.md"));
    assert!(
        spec.contains("Monsters roam the world and defend their dens."),
        "the Purpose edit landed:\n{spec}"
    );
    assert!(
        !spec.contains("Monsters are not built yet."),
        "the stale sentence is gone:\n{spec}"
    );
    assert_eq!(
        git(dir.path(), &["status", "--porcelain", "--", ".coding/openspec"]),
        "",
        "the close leaves no spec file uncommitted"
    );
}

// ── 4. revisions inside one plan ──────────────────────────────────────────

#[tokio::test]
async fn requirement_revised_twice_lists_both_rejected_versions() {
    let dir = tempfile::tempdir().unwrap();
    init_repo(
        dir.path(),
        GOVERNED_CONFIG,
        &monsters_spec("Monsters roam the world and defend their dens."),
    );
    let board = repo_board(dir.path());
    let plan = board
        .create(PlanDraft {
            spec_deltas: vec![added(
                "monsters",
                "Turret aggro",
                "The system SHALL target the engineer first.",
                "added 'Turret aggro'",
            )],
            ..draft("Monsters pick targets", vec![dens_step()])
        })
        .unwrap();

    // Two revisions, each saying why the previous rule was rejected.
    board
        .update(
            &plan.id,
            PlanEdit {
                spec_deltas: vec![modified(
                    "monsters",
                    "Turret aggro",
                    "The system SHALL target the most damaged turret.",
                    "revised 'Turret aggro'",
                    "engineers had no target",
                )],
                ..PlanEdit::default()
            },
        )
        .unwrap();
    board
        .update(
            &plan.id,
            PlanEdit {
                spec_deltas: vec![modified(
                    "monsters",
                    "Turret aggro",
                    "The system SHALL roll a damage-weighted chance per turret kind.",
                    "revised 'Turret aggro'",
                    "targeting one turret ignored the others",
                )],
                ..PlanEdit::default()
            },
        )
        .unwrap();
    complete_steps(&board, &plan.id);

    let closed = board.try_close(&plan.id, &PassingLedger::new()).await;
    assert!(
        matches!(closed, CloseOutcome::Closed { .. }),
        "the plan closes, got {closed:?}"
    );

    let spec = read(&dir.path().join(".coding/openspec/specs/monsters/spec.md"));
    let block = requirement_block(&spec, "Turret aggro");
    assert!(
        block.contains("damage-weighted chance per turret kind"),
        "the last version is the live rule:\n{block}"
    );
    assert!(
        block.contains(&format!(
            "Superseded during plan {}: \"The system SHALL target the engineer first.\" \
             — rejected because engineers had no target",
            plan.id
        )),
        "the first rejected version is kept:\n{block}"
    );
    assert!(
        block.contains(&format!(
            "Superseded during plan {}: \"The system SHALL target the most damaged turret.\" \
             — rejected because targeting one turret ignored the others",
            plan.id
        )),
        "the second rejected version is kept:\n{block}"
    );

    let plan_lines: Vec<&str> = requirement_history(block)
        .into_iter()
        .filter(|line| line.contains(&format!("plan {}", plan.id)))
        .collect();
    assert_eq!(
        plan_lines.len(),
        1,
        "one History line for the plan, not one per revision:\n{block}"
    );
    // The note ends with the marker; the archive link follows it on the line.
    let note = plan_lines[0]
        .split(" · [change]")
        .next()
        .unwrap_or(plan_lines[0]);
    assert!(
        note.trim_end().ends_with("(revised during plan)"),
        "the History note says the rule was revised: {}",
        plan_lines[0]
    );
}

// ── 5. backfill of an already-closed plan ─────────────────────────────────

#[tokio::test]
async fn backfill_writes_history_for_an_old_plan() {
    let dir = tempfile::tempdir().unwrap();
    init_repo(
        dir.path(),
        GOVERNED_CONFIG,
        &monsters_spec("Monsters roam the world and defend their dens."),
    );
    let board = repo_board(dir.path());
    // This plan changed creature code but declared no spec impact, as the three
    // FactoryGame plans did: it closes without touching the spec.
    let plan = board
        .create(PlanDraft {
            no_spec_impact: Some(
                "the dens tuning changes no behaviour any current spec describes".to_string(),
            ),
            ..draft("Dens stop overlapping", vec![dens_step()])
        })
        .unwrap();
    complete_steps(&board, &plan.id);
    let closed = board.try_close(&plan.id, &PassingLedger::new()).await;
    assert!(
        matches!(
            closed,
            CloseOutcome::Closed {
                spec_commit: None,
                ..
            }
        ),
        "a plan with no spec change writes no spec commit, got {closed:?}"
    );

    // The report owes this plan an entry in monsters' spec.
    let before = board.hygiene().await.expect("a hygiene report");
    assert!(
        before
            .needs_backfill
            .iter()
            .any(|(plan_id, _, capability, _)| plan_id == &plan.id && capability == "monsters"),
        "the hygiene report lists the plan as needing a backfill: {}",
        before.render()
    );

    // Backfill it after the fact.
    let outcome = board
        .backfill_spec(
            &plan.id,
            vec![added(
                "monsters",
                "Dens stop overlapping",
                "The system SHALL keep dens at least one region apart.",
                "backfilled 'Dens stop overlapping'",
            )],
            Vec::new(),
            &PassingLedger::with_merges(&["abc1234"]),
        )
        .await
        .unwrap_or_else(|e| panic!("the backfill applies: {e}"));
    assert!(
        outcome.archive_dir.ends_with("-backfill"),
        "the archive folder is marked as a backfill: {}",
        outcome.archive_dir
    );
    assert!(outcome.spec_commit.is_some(), "the backfill commits");

    // One commit, on the backfill's subject.
    let subject = git(dir.path(), &["log", "-1", "--format=%s"]);
    assert_eq!(
        subject,
        format!("spec: backfill plan {} {}", plan.id, plan.title),
        "the backfill commit names the plan"
    );

    // Both the requirement History and the spec-level History record it.
    let spec = read(&dir.path().join(".coding/openspec/specs/monsters/spec.md"));
    let block = requirement_block(&spec, "Dens stop overlapping");
    assert!(
        block.contains("backfilled ") && block.contains("abc1234"),
        "the requirement History says it was backfilled with the plan's merge commits:\n{block}"
    );
    let history = section(&spec, "History");
    assert!(
        history.contains(&format!("plan {}", plan.id)) && history.contains("backfilled "),
        "the spec-level History names the backfilled plan:\n{history}"
    );

    // The debt is paid: the report no longer lists the plan.
    let after = board.hygiene().await.expect("a hygiene report");
    assert!(
        !after
            .needs_backfill
            .iter()
            .any(|(plan_id, _, _, _)| plan_id == &plan.id),
        "no backfill is owed after the backfill: {}",
        after.render()
    );
    assert_eq!(
        git(dir.path(), &["status", "--porcelain", "--", ".coding/openspec"]),
        "",
        "the backfill leaves no spec file uncommitted"
    );
}


/// Decision D11: a closed plan owes a backfill for a capability only if it
/// closed on or after that capability's `spec.md` was first committed.
#[tokio::test]
async fn backfill_report_ignores_plans_closed_before_the_spec_existed() {
    let dir = tempfile::tempdir().unwrap();
    init_repo(
        dir.path(),
        GOVERNED_CONFIG,
        &monsters_spec("Monsters roam the world and defend their dens."),
    );
    let board = repo_board(dir.path());
    let plan = board
        .create(PlanDraft {
            no_spec_impact: Some(
                "the dens tuning changes no behaviour any current spec describes".to_string(),
            ),
            ..draft("Dens stop overlapping", vec![dens_step()])
        })
        .unwrap();
    complete_steps(&board, &plan.id);
    let closed = board.try_close(&plan.id, &PassingLedger::new()).await;
    assert!(
        matches!(closed, CloseOutcome::Closed { .. }),
        "the plan closes without touching a spec, got {closed:?}"
    );

    // A second capability appears afterwards and owns the same creature folder:
    // it learns about the file later, so its spec cannot owe a plan that closed
    // before it existed. The commit is stamped in the future to make the
    // ordering unambiguous on any clock.
    write(
        &dir.path().join(".coding/openspec/config.yaml"),
        &format!("{GOVERNED_CONFIG}  beasts:\n    - crates/fg_sim/src/world/creatures/**\n"),
    );
    write(
        &dir.path().join(".coding/openspec/specs/beasts/spec.md"),
        "# beasts\n\n## Purpose\nBeasts share the creature folder.\n\n## Requirements\n\n\
         ### Requirement: Beasts roam\n\nThe system SHALL let beasts roam.\n",
    );
    git(dir.path(), &["add", "-A"]);
    commit_at(
        dir.path(),
        "add the beasts capability",
        "2035-01-01T00:00:00+0000",
    );

    let report = board.hygiene().await.expect("a hygiene report");
    let owed: Vec<&str> = report
        .needs_backfill
        .iter()
        .filter(|(plan_id, _, _, _)| plan_id == &plan.id)
        .map(|(_, _, capability, _)| capability.as_str())
        .collect();
    assert!(
        owed.contains(&"monsters"),
        "monsters' spec existed when the plan closed, so the plan owes its entry: {}",
        report.render()
    );
    assert!(
        !owed.contains(&"beasts"),
        "beasts' spec was first committed after the close, so it owes nothing: {}",
        report.render()
    );
}
