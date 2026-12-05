+++
title = "the shared-service lease dir (used by the models host; no watchdog)"
supersedes = "2026-11-19-shared-laya-serve-lease-mechanism-and-its-watchd"
created = "2026-12-03"
evidence = "src/host/shared_service.rs; src-tauri/mnemo2-app/src/mnemo2_mcp.rs has no laya-watchdog arm."
+++

src/host/shared_service.rs (re-exported as `mnemo::shared_service`) implements a machine-wide shared service through a lease dir under ~/.mnemo/run/<service>/: service.json plus one lease-<pid>.json per attached instance, with take_lease, live_leases, read_service/write_service/remove_service_if_pid, with_spawn_lock_wait, detach, kill_service_tree and kill_detached_tree. Its only user now is the shared models host (src/host/models_host.rs, ~/.mnemo/run/models/). The laya-serve user and the `mnemo2-mcp laya-watchdog` subprocess are removed.
