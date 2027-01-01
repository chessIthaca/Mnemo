In every project Mnemo opens, Git ignores the scratch folder `.coding/tmp/` (task texts for agents, held plan drafts) and the screenshot folder `.coding/browser/`, so they can never end up in a commit by accident.

Why: Mnemo writes two kinds of private scratch files into the project it has open: agent task texts and held plan drafts under `.coding/tmp/` (`AGENT_PROMPT_DIR` in `src-tauri/src/mnemo2/team/dispatch.rs`, `DRAFTS_DIR` in `src/app/plan_drafts.rs`), and web page screenshots under `.coding/browser/screenshots/` (`SCREENSHOT_DIR` in `src/tool/browser/mod.rs`). Both code comments claim `.coding/tmp` is git-ignored, but only this repository's own `.gitignore` does that.

Root cause: `MANAGED_GITIGNORE_ENTRIES` in `src/project/scaffold.rs` is the one list of Mnemo's per-machine files, and it lacks both folders. Two things read the list: `seed_git_files` (the project's `.gitignore`, headless init) and `ignore_project_caches` in `src-tauri/src/mnemo2/runtime.rs` (the repository's local `info/exclude`, every time Mnemo2 opens a project). The second is the live path in the Mnemo2 app. Screenshots are covered only by a separate line that `ensure_screenshot_exclude` in `src/app/worktrees.rs` adds when a worker checkout is provisioned; a screenshot taken before that is not ignored.

Decisions:
- Fix the list, nothing else. Both readers pick the entries up, existing projects get them the next time Mnemo opens them, and a user's tracked `.gitignore` is not touched by that.
- The entries are exactly `.coding/tmp/` and `.coding/browser/`. The whole browser folder, not only `screenshots/`, because everything in it is per-machine.
- `ensure_screenshot_exclude` stays as it is: a headless run that never opens the Mnemo2 runtime still needs it. A second, overlapping line in `info/exclude` is harmless.
- Files already committed stay tracked. Nothing is removed from any repository.

Regression test: `opening_a_project_keeps_task_texts_and_screenshots_out_of_git` in `src-tauri/src/mnemo2/runtime/tests.rs`. Without the fix it fails because `git status` lists the task text and the screenshot.

Verification: `cargo test -p mnemo --lib project::scaffold`, `cargo test -p mnemo-app --features mnemo2 --lib opening_a_project_keeps_task_texts`, then the worker commands of `.coding/checks.toml`.
