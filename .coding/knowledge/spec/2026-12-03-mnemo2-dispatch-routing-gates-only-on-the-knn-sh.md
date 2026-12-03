+++
title = "Mnemo2 dispatch routing gates only on the kNN share over the routing log"
supersedes = "2026-11-04-mnemo2-dispatch-routing-gates-on-laya-s-top-prob"
created = "2026-12-03"
evidence = "Tests auto_tier_uses_knn_when_it_clears and auto_tier_falls_back_without_knn."
+++

answer_confidence and the classifier confidence gates (min_confidence_4/3/2) are gone. The only gate left is the kNN overlay: classify_dispatch (src-tauri/src/mnemo2/dispatch_routing.rs) asks RouteKnn (src/agent/route_knn.rs) and uses its vote only when at least knn_min_rows (30) labelled workers exist and the top share is at least knn_min_share (0.80). The route row records the hint's tier and share. See "DECISION: Laya is removed; the lead picks the tier and a kNN over past outcomes is only a hint".
