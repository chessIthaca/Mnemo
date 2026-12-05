+++
title = "Settings > Tiers shows the routing hint; there is no Laya question or check"
supersedes = "2026-11-06-laya-asks-one-question-and-checks-itself-like-in"
created = "2026-12-03"
evidence = "src-tauri/src/mnemo2/indexing.rs test the_snapshot_has_no_laya_pass."
+++

The automatic Laya check (laya_check.rs) and the 'laya' indexing pass are removed. Settings > Tiers shows only the Routing hint block: the learned-step count, and Show/Hide hints, which maps onto [routing] mode. The kNN gates and the fallback tier stay config-only in mnemo2.toml [routing]. See "SPEC: Mnemo2 has no Laya to manage; Settings > Tiers shows the routing hint block".
