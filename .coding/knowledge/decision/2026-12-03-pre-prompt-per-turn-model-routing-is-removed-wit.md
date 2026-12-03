+++
title = "Pre-prompt per-turn model routing is removed with Laya"
supersedes = "2027-01-11-pre-prompt-model-routing-classifier-section-bloc"
created = "2026-12-03"
evidence = "src/agent/loop_impl.rs set_skip_turn_routing doc; src/config/general.rs test old_laya_and_routing_tables_are_ignored_and_dropped_on_save."
+++

The kernel's per-turn routing is gone: RoutingGate, model_routing.rs, the resolver's routing hooks, `[general.routing]` RoutingConfig and the RoutingNotice event. `skip_turn_routing` remains as a documented no-op for API compatibility. Old `[general.routing]` tables are ignored and dropped on save. See "DECISION: Laya is removed; the lead picks the tier and a kNN over past outcomes is only a hint".
