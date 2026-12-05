+++
title = "The hosted Jev classifier mode is removed; the laya-hosted name stays reserved"
supersedes = "2026-12-02-laya-can-run-on-a-hosted-jev-compatible-service"
created = "2026-12-03"
evidence = "Tests laya_hosted_endpoint_name_still_rejected (patch.rs) and endpoints_save_prunes_laya_hosted_key (config/mod.rs)."
+++

Mnemo no longer talks to a hosted Jev-compatible classifier. `[general.laya] hosted_url` is ignored on load and dropped on save. `laya-hosted` stays a reserved endpoint name (src/config/patch.rs validate_endpoint_set, "'laya-hosted' is reserved"). Config::save_all prunes a stale `laya-hosted` entry from keys.toml (keeping mcp-* tokens), so no new endpoint can inherit the old key.
