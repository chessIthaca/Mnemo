# Plan: A Markdown-only change still runs the checks whose [paths] claim it

## Goal
For a Markdown-only diff, a command runs when one of its [paths] globs matches a changed path; every other command is still skipped as documentation-only, so a docs/*.md-only diff still runs nothing.

## Kind
bug_fixing

## Context
ROOT CAUSE: `skip_reasons` in src-tauri/src/mnemo2/team/check_run.rs (around line 697-738) returns `Some(SKIPPED_DOCS_ONLY)` for every command as soon as `changes.iter().all(ChangedPath::is_markdown_only)` — before it ever consults `paths`. The same function serves worker runs (check_run.rs ~2021, ~2094) and merge trains (merge_train.rs ~506, ~619), so fixing it there fixes both.

FIX (decided): in the Markdown-only branch, when `paths` is non-empty, decide per command: a command with a `[paths]` entry whose globs match any changed path (a rename counts both sides, same `sides` closure / `glob_matches` as below) runs (`None`); every other command — no entry, or no glob match — keeps `Some(SKIPPED_DOCS_ONLY)`. When `paths` is empty the Markdown-only diff still skips everything. Do not change the non-Markdown branches (unknown/empty diff, checks.toml changed, unclaimed non-Markdown path → run everything; otherwise per-glob skip with SKIPPED_NO_PATH). Do NOT touch `phase3::docs_only_change` / `ChangedPath::is_markdown_only` (the review lane uses them). Keep the docs-only all-skipped notice logic at check_run.rs ~1824 working: it already only fires when every outcome is the docs-only skip.

Update the doc comment on `skip_reasons` and the comment block in .coding/checks.toml's [paths] header ("a changed file no entry lists (that is not Markdown) ..." → add that a Markdown file a command's globs match runs that command).

REGRESSION TEST: `a_markdown_change_under_a_command_globs_runs_that_command` in src-tauri/src/mnemo2/team/tests/check_run_tests.rs. Build `CheckPaths` with `super::spawn::load_check_paths(dir)` from a tempdir holding a `.coding/checks.toml` (reuse the `checks_toml` helper and `LEAD_A`/`LEAD_B` consts there) with `[paths]` LEAD_A = ["mnemo2/plugin/**"], LEAD_B = ["src/**"]; construct `phase3::ChangedPath` values directly (kind Doc, binary false). Assert: changes = [mnemo2/plugin/skills/mnemo-lead/SKILL.md] → reasons [None, Some(_)]; changes = [docs/guide.md] → every reason Some(_). Without the fix the first assertion fails (both Some). Wrap in `crate::mnemo2::test_budget::within_budget` like the neighbouring tests if it is async; a plain #[test] is fine if nothing awaits. The existing `a_docs_only_train_skips_everything` (NOTES.md, no glob match) must still pass unchanged.

VERIFY: `cargo test -p mnemo-app --features mnemo2 --lib -- check_run_tests` and `cargo test -p mnemo-app --features mnemo2 --lib -- a_docs_only` and `cargo clippy -p mnemo-app --features mnemo2 --all-targets`. Never run cargo fmt (repo-wide red, not a gate). For code lookups use Mnemo search/graph_search, not grep.

## Acceptance scenarios
- skip_reasons for a diff of only mnemo2/plugin/skills/x/SKILL.md, with LEAD_A's globs ["mnemo2/plugin/**"] and LEAD_B's ["src/**"], returns [None, Some(docs-only)]
- skip_reasons for a diff of only docs/guide.md returns a skip for every command
- cargo test -p mnemo-app --features mnemo2 --lib -- a_markdown_change_under_a_command_globs_runs_that_command passes

## Spec changes

### check-runs

#### MODIFIED Requirements

##### Requirement: A run skips the commands a change cannot affect
A run SHALL read the change it is checking against the merge base and skip a command whose `[paths]` globs match no changed path. For a Markdown-only change a run SHALL skip every command except one whose `[paths]` globs match a changed path, which SHALL run. A run SHALL NOT skip anything when the change is unknown or empty, when `.coding/checks.toml` itself changed, or when any non-Markdown path matches no command's globs at all.

**Why:** The slowest part of a worker's turn was running the whole battery for a diff that touched one frontend file or one paragraph of documentation, so path scoping skips what a change cannot affect. Skipping every command for any Markdown-only diff was too broad: the Rust crates embed Markdown (mnemo2/plugin skills, .coding/skills) that tests guard, so SKILL.md edits merged untested. A glob that names a Markdown path is the checks file saying that Markdown matters; ignoring it was rejected, and so was dropping the docs-only skip altogether, which would rerun the battery for every plain docs edit. The three fallbacks still run everything, so a wrong skip can only come from a glob the checks file itself declares.

**Decisions:**
- Markdown-only diffs keep the documentation-only skip reason for commands no glob claims, including commands without a [paths] entry; only a positive glob match turns a command back on.

###### Scenario: A Markdown-only change
- **WHEN** a worker's diff touches only Markdown that no command's globs match
- **THEN** every command is skipped for that reason
- **AND** the run reports the skips instead of a bare pass

###### Scenario: Markdown a command claims
- **WHEN** a worker's diff touches only Markdown under mnemo2/plugin/skills/
- **WHEN** and a command's [paths] globs include mnemo2/plugin/**
- **THEN** that command runs
- **AND** every other command is skipped as documentation-only

###### Scenario: The checks file changed
- **WHEN** a diff changes `.coding/checks.toml`
- **THEN** nothing is skipped

###### Scenario: A path no command claims
- **WHEN** a diff changes a non-Markdown path that no command's globs match
- **THEN** every command runs

## Steps
- [x] 1. **Markdown-only diffs honour [paths] in skip_reasons, with regression test** — Files: src-tauri/src/mnemo2/team/check_run.rs (`skip_reasons` and its doc comment), src-tauri/src/mnemo2/team/tests/check_run_tests.rs (new test `a_markdown_change_under_a_command_globs_runs_that_command`), .coding/checks.toml ([paths] header comment only — no command or glob changes). Change the Markdown-only early return as described in the plan context: per command, `None` when the command has globs and any changed path (both rename sides) matches one, else `Some(SKIPPED_DOCS_ONLY)`; with empty `paths` keep skipping everything. Done: the new test passes and fails without the fix; `a_docs_only_train_skips_everything`, `a_train_skips_commands_no_member_change_touches`, `a_branch_cannot_loosen_a_paths_entry` and `a_docs_only_worker_records_skipped_checks_without_running_them` still pass; clippy with --features mnemo2 is clean. Do not touch phase3.rs, merge_train.rs or the review-lane code.

## Bug
A worker diff that changes only Markdown skips every check, even a command whose `.coding/checks.toml` [paths] globs match the changed file. checks.toml lists `mnemo2/plugin/**` and `.coding/skills/**` for `cargo test --workspace --no-fail-fast` because the Rust crates embed those files, and `plugin_skills_and_instructions_name_only_listed_tools` guards the skill files — so a SKILL.md edit under mnemo2/plugin/skills/ merges with no test run.

## Regression test
a_markdown_change_under_a_command_globs_runs_that_command

## Progress
- 2026-12-04 step 1 done: step 1 merged: mdPathsCheck01 (mdPathsCheck01) on deepseek-v4.1-flash, merge commit 3dfa683f; review: The fix matches the plan. When a diff is Markdown only, skip_reasons now checks each command's [paths] globs, rename sides included. A command whose globs match a changed path runs. Every other command keeps the docs-only skip, and so does an empty [paths]. The non-Markdown branches behave as before, apart from a shared `matches` closure. The regression test covers both the SKILL.md case and the docs/guide.md case.
- 2026-12-04: Step 1 merged as 3dfa683f (worker mdPathsCheck01). The regression test, the docs-only tests and all four worker checks passed on tip 1d9f7d1e.
