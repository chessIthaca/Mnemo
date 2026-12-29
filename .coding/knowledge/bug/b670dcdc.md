+++
title = "Code-graph watcher never opens new files, so Rust builds keep their incremental cache"
created = "2026-12-22"
commit = "4081c49635ffdda9904c6910819e7a704c50b33d"
+++

Symptom: On Windows the code-graph watcher briefly opens every file created anywhere under the project, target/ included, so compiler and linker renames fail and Rust projects Mnemo watches lose their incremental builds. · regression test: a_new_file_is_never_opened_to_classify_it

Full record for plan b670dcdc (see .coding/plans/b670dcdc.md for the plan file).

regression test: a_new_file_is_never_opened_to_classify_it · path .coding/plans/b670dcdc.md · branch wt/mnemo @ 4081c496 (unmerged — exists only on this branch)
