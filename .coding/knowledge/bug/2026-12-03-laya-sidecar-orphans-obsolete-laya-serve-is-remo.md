+++
title = "Laya sidecar orphans (obsolete: laya-serve is removed; leftovers are cleaned on start)"
supersedes = "d21bb4c0"
created = "2026-12-03"
evidence = "src-tauri/src/mnemo2/laya_cleanup.rs; test cleanup_removes_laya_artifacts_keeps_dispatch_log."
+++

Obsolete. Mnemo no longer spawns laya-serve. On start, laya_cleanup.rs deletes ~/.mnemo/run/laya and the old runtime download. A file locked by a still-running old laya-serve is skipped and retried on the next start. The kill-on-close job pattern (src/process_tree.rs KillOnCloseJob) still owns other child process trees.
