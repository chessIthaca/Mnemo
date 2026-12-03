+++
title = "The Laya managed runtime, its sidecar and its download are removed"
supersedes = "2027-01-11-laya-managed-runtime-sidecar-lifecycle-setup-inv-4"
created = "2026-12-03"
evidence = "Test cleanup_removes_laya_artifacts_keeps_dispatch_log (laya_cleanup.rs); src/host/util.rs tests."
+++

src/host/laya.rs (the LayaManager, the uv download and the laya-serve sidecar) is deleted, together with the zip/tar/flate2 dependencies. The generic helpers it held (exe_name, dir_size, hide_console_window) now live in src/host/util.rs. On start, src-tauri/src/mnemo2/laya_cleanup.rs removes the old ~/.mnemo/laya/{bin,venv,hf,markers}, finetune-*/server-*.log/uv-download-* leftovers, the retired training files and ~/.mnemo/run/laya. It keeps laya/training/dispatch_routing.jsonl and learnings_imports.json. See "DECISION: Laya is removed; the lead picks the tier and a kNN over past outcomes is only a hint".
