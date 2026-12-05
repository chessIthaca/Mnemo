+++
title = "Mnemo2 engines attach no classifier (Laya removed)"
supersedes = "2026-11-01-mnemo2-attaches-laya-once-per-engine-through-set"
created = "2026-12-03"
evidence = "src/headless/setup.rs test reload_outcome_reloaded_carries_no_laya_notice; src/host/brain.rs Brain struct."
+++

wire_brain (src/host/brain.rs) has no classifier slot or status. Headless Setup has no attach_laya, classifier_setup, LayaRuntime step or SetupStatus.classifier. ReloadOutcome::Reloaded is a unit variant. Dispatch routing uses only the kNN hint (src/agent/route_knn.rs). See "DECISION: Laya is removed; the lead picks the tier and a kNN over past outcomes is only a hint".
