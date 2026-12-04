+++
title = "A Markdown-only change still runs the checks whose [paths] claim it"
created = "2026-12-04"
+++

Symptom: A worker diff that changes only Markdown skips every check, even a command whose `.coding/checks.toml` [paths] globs match the changed file. checks.toml lists `mnemo2/plugin/**` and `.coding/skills/**` for `cargo test --workspace --no-fail-fast` because the Rust crates embed those files, and `plugin_skills_and_instructions_name_only_listed_tools` guards the skill files — so a SKILL.md edit under mnemo2/plugin/skills/ merges with no test run. · regression test: a_markdown_change_under_a_command_globs_runs_that_command

Full record for plan adae23e3 (see .coding/plans/adae23e3.md for the plan file).

regression test: a_markdown_change_under_a_command_globs_runs_that_command · path .coding/plans/adae23e3.md · branch wt/mnemo @ 8bb1c0ba (unmerged — exists only on this branch)
