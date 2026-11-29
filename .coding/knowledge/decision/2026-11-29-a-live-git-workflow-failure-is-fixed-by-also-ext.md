+++
title = "a live git workflow failure is fixed by also extending FakeGit"
created = "2026-11-29"
evidence = "The user said on 2026-11-29: \"as a general rule, if the live git workflow ever breaks that means we have to improve our mock git\"."
+++

When Mnemo's real git workflow breaks (merges, merge trains, the check-run head guard, worktrees, pools, remote nodes), the fix must also make the mock git (src-tauri/src/mnemo2/git_fake/, FakeGit and TestGit) model the failing behaviour, with a fake-git regression test. Where the behaviour is part of the Git trait contract, also add a FakeGit/CliGit contract test (git_fake/contract_tests.rs). The real-git tier runs only on request, so worker and train checks depend on the fake. A live break means the fake missed something, and the fake must catch it next time. Applies to every bug_fixing plan about live git behaviour: add a step or decision "extend FakeGit to model X".
