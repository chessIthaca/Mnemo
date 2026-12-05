+++
title = "score the routing hint and the lead's tier picks with mnemo2_route_eval --proven"
supersedes = "2026-12-02-score-a-hosted-jev-compatible-classifier-with-mn"
created = "2026-12-03"
evidence = "src-tauri/mnemo2-app/examples/mnemo2_route_eval.rs; route_eval.rs evaluate_proven."
+++

mnemo2_route_eval no longer takes a classifier: the --laya-url, --api-key-env and --model flags and the Laya corpus modes are gone. Run `cargo run -p mnemo2-app --example mnemo2_route_eval -- --proven`. It builds proven cases from dispatch_routing.jsonl (src-tauri/src/mnemo2/route_eval.rs proven_cases), then scores the kNN hint leave-one-out (RouteKnn::classify_excluding) and the lead's recorded lead_tier against the proven tiers (evaluate_proven).
