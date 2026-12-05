+++
title = "Mnemo2 has no Laya to manage; Settings > Tiers shows the routing hint block"
supersedes = "2026-11-02-mnemo2-manages-laya-from-settings-decisions-and"
created = "2026-12-03"
evidence = "mnemo2/src/components/TiersPage.test.ts; src-tauri/src/mnemo2/routing_settings.rs."
+++

Mnemo2 no longer attaches or manages a classifier. The Laya settings, install, check and hosted mode are gone. Settings > Tiers shows a "Routing hint" block (mnemo2/src/lib/routingSettings.ts, TiersPage.svelte) with "Learned from N finished steps; hints start at 30" and a Show/Hide choice: Hide writes mode off, and Show writes suggest from off. The backend commands are routing_settings_status, routing_log_summary, tiers_top_control_status, save_tiers_top_control and update_routing_settings (src-tauri/src/mnemo2/routing_settings.rs). See "DECISION: Laya is removed; the lead picks the tier and a kNN over past outcomes is only a hint".
