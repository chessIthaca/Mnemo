+++
title = "OpenSpec requirements carry Why, Decisions and History, kept up to date at plan close"
created = "2026-12-03"
evidence = "The tests are apply_recorded_* and two_modifies_of_one_requirement_in_one_plan_both_apply in src/openspec/delta.rs, previous_md_is_written_before_the_live_spec in src/app/openspec/archive.rs, plan_create_refuses_a_delta_without_why in src/app/tool/workflow/board.rs, and indexed_requirement_digest_includes_why. The lead checks passed on the combined branch."
+++

Each requirement in .coding/openspec/specs/<cap>/spec.md is laid out in this order: a SHALL/MUST paragraph, then the optional labelled blocks `**Why:**`, `**Decisions:**` (bullets) and `**History:**` (raw bullets, newest last), then the `#### Scenario:` blocks. History lines have the form `- <date> · <op> · plan <id> "<title>" · <note> [· [change](../../changes/archive/<dir>/)]`. The separator is U+00B7, and a line has no link when no archive folder exists.
At plan close, apply_recorded (src/openspec/delta.rs) appends one History line per added, modified or renamed requirement. A removed requirement moves to a `## Removed Requirements` section with its reason. The archive writes specs/<cap>/previous.md with the verbatim old blocks, and the archive files are written before the live spec, with the marker last. Retried closes converge for MODIFIED and RENAMED only; a crash mid-close with ADDED or REMOVED still needs plan_update.
plan_create and plan_update refuse an added or modified delta requirement whose `why` is shorter than 40 characters, listing every offender. Delta JSON may also carry `decisions` and a one-line `change` note. plan_update also accepts `spec_impact`.
memory_search digests include a `Why:` line and `History: N revisions`.
There are 28 capabilities (8 backfilled, 20 new). The specs follow a human H1, then ## Purpose, then ## Requirements.
