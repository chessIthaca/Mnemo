+++
title = "a git ceiling equal to git's start folder is ignored; set the ceiling at the checkout root"
created = "2026-11-28"
evidence = "tests a_git_command_in_the_temp_dir_cannot_touch_the_enclosing_checkout and a_check_command_that_changes_head_fails_the_run"
+++

git ignores a GIT_CEILING_DIRECTORIES entry that equals the folder it starts in (checked with git 2.55), so a ceiling at target/ does not stop git started in target/ from finding the enclosing checkout. Tests whose project root resolved to target/ (TMP points there, and a workflow built from <tempdir>/plans takes its root two levels up) ran branch preparation in target/ and switched branches in the checkout under test. That is invisible on a branch, but in a detached checkout, such as a merge-train run, it silently replaced the code being tested. The rule: set GIT_CEILING_DIRECTORIES to the checkout root in .cargo/config.toml [env] (value ".", relative = true); give tests a root of <tempdir>/.coding/plans; and have check runs record HEAD and fail when a command moves it (RunChecksTool::with_head_guard).
